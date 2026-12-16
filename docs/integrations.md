# Choose an integration

Choose one place to rewrite each piece of input. For example, if an agent
already compresses a tool result before adding it to history, do not run a
second rewrite over that history and add the two savings estimates together.

| What you control | Start here | What crosses the boundary |
| --- | --- | --- |
| Application code that builds a request | [Python or Node SDK](sdk-migration.md) | Prepare locally, inspect the decision and send the selected output with your own client. |
| Files, stdin or build logs | [CLI](../README.md#interfaces) | Give the next command only the output you chose. No proxy is needed. |
| Agent tools but not the model client | [MCP over stdio](../README.md#coding-agents-and-mcp-integration) | The agent must call the tool. Registration alone does not intercept provider traffic. |
| A Python service receiving requests | [ASGI middleware](asgi.md) | Prepare eligible request bodies inside the app. The middleware does not forward to a provider. |
| A client with a configurable provider base URL | [Forwarding proxy](configuration.md#provider-observation-routes) | The proxy forwards to a trusted upstream. Use [observe mode](configuration.md#observe-mode) first only if that upstream may receive the original **unredacted** body. |
| A client that can call a local HTTP service before sending | [Local compression sessions](configuration.md#local-compression-sessions) | Call `/v1/compress` locally and send the result yourself. This endpoint does not complete the model request. |

For a shared host, review [deployment and access controls](deployment.md)
before changing the bind address. For a framework-specific callback, check the
[LiteLLM guide](integrations/litellm.md) rather than combining it with another
rewrite by default.

## Preserve a reusable prompt prefix

1. Keep instructions, tool definitions and prior turns in the same order and
   representation. Append changing data at the end. Replay what you **sent**,
   not a freshly compressed copy of the original history.
2. On supported forwarding routes, prefer the default `--cache-mode stable`.
   It can pin policy for a recognized session. Token mode applies the current
   policy instead. Never share a session ID between unrelated conversations.
3. If you know the boundary, [freeze the leading entries](configuration.md#freeze-the-provider-prefix).
   For example, with two replayed messages and a new third message, use
   `frozen_prefix_messages = 2` under `[policy]`. This excludes those entries
   from optional rewrites, not mandatory masking. A parallel result batch
   crossing the boundary stays inline as a unit.

A provider prompt-cache hit still generates a new answer. The optional
[local response cache](configuration.md#exact-response-cache) instead returns
a previous answer. Leave it off when comparing provider behavior. Check
reported cache reads and writes separately from local token estimates;
[stable layout](cache-layout.md) guarantees neither a hit nor a lower bill.
