# Lossless request preparation in ASGI

`tokenfold.integrations.asgi.TokenfoldMiddleware` is an optional pure-ASGI
middleware. The base Tokenfold package does not install FastAPI, Starlette,
or an ASGI server. The middleware does not contact a provider, write
originals, record telemetry, or handle the response stream.

## FastAPI example

Use [FastAPI's ASGI middleware registration](https://fastapi.tiangolo.com/advanced/middleware/#adding-asgi-middlewares)
on a trusted ingress whose selected endpoint accepts unsigned provider JSON:

```python
from fastapi import FastAPI
from tokenfold.integrations.asgi import TokenfoldMiddleware

app = FastAPI()
app.add_middleware(
    TokenfoldMiddleware,
    routes={"/internal/provider/chat": "openai_chat"},
    max_body_bytes=32 * 1024,
)


@app.post("/internal/provider/chat")
async def receive_chat(body: dict):
    # Keep the application's own admission and provider dispatch here.
    # This example does not send the body anywhere.
    return {"accepted": True}
```

Supported explicit protocols are `openai_chat`, `openai_responses`,
`anthropic_messages`, and `gemini_generate`. Only configured POST paths are
eligible. The middleware uses the exact decoded ASGI `path`, requires
matching bytes when the server provides `raw_path`, and leaves nonempty
`root_path` and query strings alone. It does not strip a mount prefix, match
templates, infer protocols from a body, or trust a forwarded path header.
Requests also pass through without buffering when `TOKENFOLD_SDK_OFF=1`.
See the [ASGI HTTP scope fields](https://asgi.readthedocs.io/en/latest/specs/www.html#http-connection-scope).

## Boundary and limits

- Use this only on named routes whose bodies can safely change byte
  representation. The middleware accepts UTF-8 `application/json` with
  optional UTF-8 charset. It bypasses authorization, cookies, content
  encoding, body-integrity headers and all headers outside a small transport
  allowlist. Do not remove authentication or signature checks to obtain
  compression. The middleware neither authenticates requests nor validates
  the whole provider schema. Other middleware and routes keep their own
  validation and limits.
- The default limit is 32 KiB, configurable up to 1 MiB. At most 128
  [ASGI request events](https://asgi.readthedocs.io/en/latest/specs/www.html#request-receive-event)
  are inspected. Oversized, interrupted, invalid, and unmodified requests
  replay the original events in order, including the event that crossed a
  limit, then delegate any later reads to the server. Leave slow-upload
  deadlines to your ASGI server. The bounded local JSON check and native
  preparation run synchronously once per complete eligible body; native
  optional planning has a 50 ms deadline and can leave the request unchanged
  on cold startup or expiry. This is not a wall-clock timeout for the request.
- An adopted edit reduces the encoded body and removes only proven,
  insignificant whitespace from eligible linked tool results. Everything
  else stays as received. The middleware delivers an edited body as one
  request event and adjusts an existing valid `Content-Length`; it never
  inserts that header when absent. If your handler relies on request chunk
  boundaries, don't opt in on that route. The original `send` callable is
  passed straight through, so streamed responses are never read or rewritten.
