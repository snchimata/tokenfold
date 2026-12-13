# Run Tokenfold in front of LiteLLM

In this arrangement, an OpenAI-compatible client connects to Tokenfold,
Tokenfold forwards to LiteLLM, and LiteLLM selects the backend. Tokenfold
does not embed LiteLLM or translate provider APIs. LiteLLM still owns backend
routing and authentication.

## Loopback example

This example uses an existing OpenAI-compatible backend at
`http://127.0.0.1:18401/v1` that accepts the model name `gpt-4o`. Use a
trusted, operator-configured backend. The credential strings below are
synthetic fixture values, not credentials for a real deployment.

In `gateway.yaml`:

```yaml
model_list:
  - model_name: gpt-4o
    litellm_params:
      model: openai/gpt-4o
      api_base: http://127.0.0.1:18401/v1
      api_key: sk-fixture-backend-not-a-credential
general_settings:
  master_key: sk-fixture-00112233445566778899aabbccddeeff
  background_health_checks: false
litellm_settings:
  telemetry: false
  num_retries: 0
```

Start an installed LiteLLM Proxy in one terminal:

```sh
LITELLM_LOCAL_MODEL_COST_MAP=True litellm \
  --host 127.0.0.1 --port 18400 --config gateway.yaml
```

Start Tokenfold in another. The Tokenfold upstream is the gateway **origin**,
without `/v1`; Tokenfold forwards the client's `/v1/chat/completions` path.

```sh
cat > tokenfold-loopback.toml <<'TOML'
[proxy]
[analytics]
enabled = false
TOML
tokenfold-proxy --bind 127.0.0.1:18765 \
  --upstream http://127.0.0.1:18400 --no-env-proxy --stateless \
  --retrieval-backend memory --config tokenfold-loopback.toml
```

Set the client's base URL to `http://127.0.0.1:18765/v1` and use the
appropriate **LiteLLM client key**. Tokenfold forwards that bearer credential;
the backend key belongs in LiteLLM, not in the client or Tokenfold. For an
actual deployment, use a restricted LiteLLM client key rather than the
administrator key shown for the isolated fixture. Neither command is a
recipe for exposing an unauthenticated public service.

## What was checked

With [LiteLLM Proxy 1.108.28](https://pypi.org/project/litellm/1.108.28/)
on Linux x86-64, a loopback-only fixture compared buffered and SSE Chat
Completions sent directly to LiteLLM with the same calls through Tokenfold.
Both clients received the same fixture answer, finish reason and reported usage.
Only the newest eligible tool-result JSON text changed, by removal of
whitespace. The earlier messages and other request fields reaching the mock
backend were unchanged after LiteLLM's normal serialization.

This check did not contact a provider. It does not qualify the reverse proxy
order, credentials or authentication modes beyond the fixture, other providers
or APIs, gateway caching, or billing. See LiteLLM's [OpenAI-compatible endpoint
configuration](https://docs.litellm.ai/docs/providers/openai_compatible) for
its supported backend settings.

## Alternative: install a pre-call callback

To prepare tool results inside an existing LiteLLM Proxy instead of running
a separate Tokenfold proxy, install `tokenfold[litellm]` in the gateway's
Python environment. This extra supplies the callback dependency, not the
LiteLLM proxy server. Pick one preparation boundary to avoid duplicate work.

In a trusted module named `gateway_hooks.py` on the proxy's Python import path:

```python
from tokenfold.integrations.litellm import TokenfoldCallback

tokenfold_callback = TokenfoldCallback()
```

Add the instance to your existing proxy configuration:

```yaml
litellm_settings:
  callbacks: ["gateway_hooks.tokenfold_callback"]
  telemetry: false
```

The asynchronous pre-call hook handles Chat Completions only. It matches
the final group of tool results to the preceding function calls by unique
ID. Missing or ambiguous matches pass through. Only JSON whitespace savings
in plain string results are eligible. A detected SDK secret redaction raises
an error instead of forwarding the original. This is not a general secret
scanner or authorization policy. Authentication, routing, response streaming
and provider translation remain with LiteLLM. The hook does not turn off
logging or tracing configured elsewhere in your gateway.
