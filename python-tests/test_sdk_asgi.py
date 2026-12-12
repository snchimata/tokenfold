"""Local ASGI protocol fixtures; no ASGI server or framework is required."""

import asyncio
import json
from collections import deque
from pathlib import Path

import pytest

from tokenfold import _native
from tokenfold.integrations.asgi import TokenfoldMiddleware


ROUTE = "/provider/chat"
ROUTES = {ROUTE: "openai_chat"}
RAW_FIXTURES = Path(__file__).resolve().parents[1] / "tests/fixtures/sdk-prepare/requests.json"
CHAT = json.loads(RAW_FIXTURES.read_text(encoding="utf-8"))[0]


def request(body=b"", more_body=False):
    return {"type": "http.request", "body": body, "more_body": more_body}


def scope(headers=None, **overrides):
    return {
        "type": "http",
        "method": "POST",
        "path": ROUTE,
        "raw_path": ROUTE.encode(),
        "root_path": "",
        "query_string": b"",
        "headers": [(b"content-type", b"application/json")] if headers is None else headers,
        **overrides,
    }


def run(app_scope, events, *, limit=32 * 1024, routes=ROUTES):
    incoming = deque(events)
    consumed = []
    observed = []
    sent = []

    async def receive():
        event = incoming.popleft()
        consumed.append(event)
        return event

    async def send(event):
        sent.append(event)

    async def app(actual_scope, app_receive, app_send):
        observed.append((actual_scope, app_receive is receive, len(consumed)))
        assert app_send is send
        for _ in events:
            event = await app_receive()
            observed.append(event)
            if event.get("type") == "http.disconnect":
                break
        await app_send({"type": "http.response.start", "status": 200,
                        "headers": [(b"content-type", b"text/event-stream")]})
        await app_send({"type": "http.response.body", "body": b"data: first\n\n", "more_body": True})
        await app_send({"type": "http.response.body", "body": b"data: second\n\n", "more_body": False})

    asyncio.run(TokenfoldMiddleware(app, routes=routes, max_body_bytes=limit)(app_scope, receive, send))
    return observed, sent


def test_explicit_post_minifies_only_the_proven_span_and_never_wraps_send():
    _native._sdk_prepare_request_json(json.dumps(CHAT["call"]))  # Cold startup is allowed to skip.
    original = CHAT["call"]["request"].encode()
    optimized = CHAT["expected"]["output"].encode()
    original_scope = scope([
        (b"accept", b"text/event-stream"),
        (b"content-type", b"application/json; charset=utf-8"),
        (b"Content-Length", str(len(original)).encode()),
        (b"accept", b"application/json"),
    ], state={"opaque": object()})
    # Our scripted application stops at disconnect, including after the single rewritten frame.
    observed, sent = run(original_scope, [request(original, True), request(), {"type": "http.disconnect"}])
    edited, bypass, received_at_entry = observed[0]
    assert not bypass
    assert received_at_entry == 2
    assert edited is not original_scope
    assert edited["headers"] == [
        original_scope["headers"][0], original_scope["headers"][1],
        (b"Content-Length", str(len(optimized)).encode()), original_scope["headers"][3],
    ]
    assert edited["state"] is original_scope["state"]
    assert original_scope["headers"][2][1] == str(len(original)).encode()
    assert observed[1:] == [request(optimized), {"type": "http.disconnect"}]
    assert [event["body"] for event in sent[1:]] == [b"data: first\n\n", b"data: second\n\n"]
    assert [event["more_body"] for event in sent[1:]] == [True, False]


@pytest.mark.parametrize("override", [
    {"type": "websocket"},
    {"type": "lifespan"},
    {"method": "GET"},
    {"path": "/unselected"},
    {"raw_path": b"/provider/ch%61t"},
    {"root_path": "/mount"},
    {"query_string": b"opaque=1"},
])
def test_unselected_scope_send_and_receive_are_forwarded_directly(override):
    original_scope = scope(**override)
    events = [request(b"not examined")]
    observed, _ = run(original_scope, events)
    assert observed[0] == (original_scope, True, 0)
    assert observed[0][0] is original_scope
    assert observed[1] is events[0]


@pytest.mark.parametrize("extra", [
    [(b"authorization", b"Bearer synthetic")],
    [(b"signature-input", b"something-bound-to-the-body")],
    [(b"x-custom-signature", b"opaque")],
    [(b"content-encoding", b"gzip")],
    [(b"connection", b"upgrade")],
    [(b"transfer-encoding", b"chunked")],
    [(b"cookie", b"session=opaque")],
    [(b"content-type", b"text/plain")],
    [(b"content-length", b"+10")],
    [(b"content-length", b"10"), (b"content-length", b"10")],
])
def test_protected_and_unknown_headers_bypass_with_original_identity(extra):
    original_scope = scope([(b"content-type", b"application/json"), *extra])
    events = [request(CHAT["call"]["request"].encode())]
    observed, _ = run(original_scope, events)
    assert observed[0] == (original_scope, True, 0)
    assert observed[0][0] is original_scope
    assert observed[1] is events[0]


def test_sdk_off_bypasses_before_reading(monkeypatch):
    monkeypatch.setenv("TOKENFOLD_SDK_OFF", "1")
    original_scope = scope()
    event = request(CHAT["call"]["request"].encode())
    observed, _ = run(original_scope, [event])
    assert observed[0] == (original_scope, True, 0)
    assert observed[1] is event


@pytest.mark.parametrize("fixture", [
    *json.loads(RAW_FIXTURES.read_text(encoding="utf-8")),
    *json.loads(RAW_FIXTURES.with_name("gemini.json").read_text(encoding="utf-8")),
], ids=lambda fixture: fixture["name"])
def test_each_explicit_protocol_uses_native_wire_and_does_not_insert_content_length(fixture):
    call = fixture["call"]
    _native._sdk_prepare_request_json(json.dumps(call))
    original_scope = scope()
    observed, _ = run(original_scope, [request(call["request"].encode())],
                      routes={ROUTE: call["protocol"]})
    assert observed[0] == (original_scope, False, 1)
    assert observed[0][0] is original_scope
    assert observed[1] == request(fixture["expected"]["output"].encode())


def test_unknown_length_replays_the_crossing_frame_then_delegates():
    events = [request(b"abc", True), request(b"defg", True), request(b"123"),
              {"type": "http.disconnect"}]
    original_scope = scope()
    observed, _ = run(original_scope, events, limit=5)
    assert observed[0] == (original_scope, False, 2)
    assert all(actual is expected for actual, expected in zip(observed[1:], events, strict=True))

    known_oversize = scope([(b"content-type", b"application/json"), (b"content-length", b"10")])
    observed, _ = run(known_oversize, events, limit=5)
    assert observed[0] == (known_oversize, True, 0)
    assert all(actual is expected for actual, expected in zip(observed[1:], events, strict=True))


def test_empty_continuations_and_disconnect_preserve_exact_event_sequence():
    original_scope = scope()
    events = [request(more_body=True) for _ in range(130)] + [request()]
    observed, _ = run(original_scope, events)
    assert observed[0] == (original_scope, False, 128)
    assert all(actual is expected for actual, expected in zip(observed[1:], events, strict=True))

    events = [request(b"{", True), {"type": "http.disconnect", "extension": "keep"}]
    observed, _ = run(original_scope, events)
    assert observed[0] == (original_scope, False, 2)
    assert all(actual is expected for actual, expected in zip(observed[1:], events, strict=True))


@pytest.mark.parametrize("body", [
    b"\xff",
    b'{"messages":[], "messages":[]}',
    b'{"messages":[{"role":"user","content":"untouched"}],"other":NaN}',
    b'{"ordinary":"not provider JSON"}',
    CHAT["call"]["request"].replace('"Keep  this"', '"short"', 1).replace('"call-1"', '"unlinked"', 1).encode(),
])
def test_invalid_or_ineligible_documents_replay_original_events(body):
    original_scope = scope()
    events = [request(body[:1], True), request(body[1:])]
    observed, _ = run(original_scope, events)
    assert observed[0] == (original_scope, False, 2)
    assert all(actual is expected for actual, expected in zip(observed[1:], events, strict=True))


def test_bad_length_and_native_failure_preserve_original_body(monkeypatch):
    body = CHAT["call"]["request"].encode()
    events = [request(body)]
    wrong_length = scope([(b"content-type", b"application/json"), (b"content-length", b"1")])
    observed, _ = run(wrong_length, events)
    assert observed[0] == (wrong_length, False, 1)
    assert observed[1] is events[0]

    def failed(_):
        raise RuntimeError("must not change downstream behavior")

    monkeypatch.setattr(_native, "_sdk_prepare_request_json", failed)
    original_scope = scope()
    observed, _ = run(original_scope, events)
    assert observed[0] == (original_scope, False, 1)
    assert observed[1] is events[0]


def test_request_event_extensions_and_unknown_route_configs_are_not_guessed():
    original_scope = scope()
    events = [dict(request(CHAT["call"]["request"].encode()), opaque={"must": "remain"})]
    observed, _ = run(original_scope, events)
    assert observed[0] == (original_scope, False, 1)
    assert observed[1] is events[0]
    for routes in [{"/glob/*": "openai_chat"}, {ROUTE: "unknown"}, {"": "openai_chat"}]:
        with pytest.raises(ValueError):
            TokenfoldMiddleware(None, routes=routes)


def test_documented_fastapi_registration_rewrites_only_the_request():
    FastAPI = pytest.importorskip("fastapi").FastAPI
    _native._sdk_prepare_request_json(json.dumps(CHAT["call"]))  # Warm the native counter.
    path = "/internal/provider/chat"
    original = CHAT["call"]["request"].encode()
    optimized = CHAT["expected"]["output"].encode()
    seen = []

    def make_app(*, prepare):
        app = FastAPI()
        if prepare:
            app.add_middleware(TokenfoldMiddleware, routes={path: "openai_chat"},
                               max_body_bytes=32 * 1024)

        @app.post(path)
        async def chat(body: dict):
            seen.append(body)
            return {"accepted": True}

        return app

    async def response(app):
        incoming = deque([request(original), {"type": "http.disconnect"}])
        sent = []

        async def receive():
            return incoming.popleft()

        async def send(event):
            sent.append(event)

        await app(scope(
            [(b"content-type", b"application/json"), (b"content-length", str(len(original)).encode())],
            path=path, raw_path=path.encode(), scheme="http", http_version="1.1",
            asgi={"version": "3.0", "spec_version": "2.5"},
            client=("127.0.0.1", 1234), server=("localhost", 80),
        ), receive, send)
        return sent

    baseline = asyncio.run(response(make_app(prepare=False)))
    prepared = asyncio.run(response(make_app(prepare=True)))
    assert seen == [json.loads(original), json.loads(optimized)]
    assert seen[0] != seen[1]
    assert prepared == baseline
    assert prepared[0]["status"] == 200
    assert json.loads(prepared[-1]["body"]) == {"accepted": True}
