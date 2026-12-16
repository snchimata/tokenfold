<h1 align="center"><img src="docs/assets/tokenfold-hero.svg" width="100%" alt="Tokenfold - More room to code. Less context wasted." /></h1>

<p align="center">
  <a href="docs/releases/0.7.0.md"><img alt="0.7.0 release notes" src="https://img.shields.io/badge/0.7.0-release_notes-13796e"></a>
  <a href="https://github.com/snchimata/tokenfold/actions/workflows/ci.yml"><img alt="CI on main" src="https://github.com/snchimata/tokenfold/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="LICENSE"><img alt="Apache 2.0" src="https://img.shields.io/badge/license-Apache_2.0-314761"></a>
  <a href="docs/platform-support.md"><img alt="Linux, macOS and Windows" src="https://img.shields.io/badge/Linux_%7C_macOS_%7C_Windows-314761"></a>
  <a href="#python-sdk"><img alt="Python 3.11+" src="https://img.shields.io/badge/Python-3.11%2B-314761"></a>
  <a href="#typescript--nodejs"><img alt="Node.js 22+" src="https://img.shields.io/badge/Node.js-22%2B-314761"></a>
</p>

**Fit more of your work into the next turn.** When you launch Claude Code or
Codex through Tokenfold, **Core** compresses repetitive tool results locally
without running another model.

**Need to choose what fits?** [Tokenfold Select v3](docs/benchmarks/select-v3.md)
is our local ranking model. It scores groups of text against your question so
the most relevant ones can fit a token budget. A dedicated proxy can
automatically rank eligible prose after you set up Select and authorize
local storage. Standard Claude Code and Codex launches stay model-free.
[Download the standalone CPU model (272 MB)](https://huggingface.co/snchimata/tokenfold-select-v3/blob/9ea02d77d716aa2c7e781a03975e33c669bce09b/int8/README.md).

[Get started](#quick-start) &middot; [Benchmarks](#tokenfold-vs-headroom) &middot;
[SDKs](#build-with-tokenfold) &middot; [Integrations](#where-tokenfold-fits-in-your-stack)

![The same 640 log entries take 11,520 tokens before compression and 5,790 after. Decoding restored every byte.](docs/assets/tokenfold-log-savings.gif)

On this synthetic log, Tokenfold left **5,730 more tokens** available for code,
instructions or other tool results. [Watch the terminal demo and try it yourself](docs/examples/agent-output.md#scale-the-dispatch-log).

## Quick start

<a id="installation"></a>
<a id="get-the-cli-and-proxy"></a>

### Coding agents and MCP integration

From the repository root with the [pinned Rust toolchain](rust-toolchain.toml),
build both binaries together:

```bash
cargo build --release --locked -p tokenfold-cli -p tokenfold-proxy
```

Add `target/release` to your PATH. Prefer a binary? See
[release downloads and verification](docs/agent-handbook.md#proxy-routing-and-measurement).

Start your installed agent:

```bash
tokenfold launch claude
# Or:
tokenfold launch codex
```

Add `--dry-run` to preview routing without starting the client.

![Claude Code or Codex sends its request through Tokenfold on loopback to your configured provider.](docs/assets/tokenfold-workflow.svg)

Standard launches inspect up to **1 MiB** by default. Tokenfold processes eligible
tool results individually and keeps the policy stable for the session. A standalone
proxy, a joined proxy or an explicit limit keeps its own settings.

## What changes?

**Which request hit a rate limit?** Look for status 429. Before and after
compression, it belongs to request 0043 and took 38 milliseconds. Tokenfold
writes the repeated labels once instead of repeating them on every line.

![Two log entries with labeled values. Request 0043 still shows status 429 and 38 ms. All eight entries shrink from 144 to 102 tokens.](docs/assets/tokenfold-terminal.svg)

[Try the log, JSON and repository examples](docs/examples/agent-output.md) without a provider key.

## Tokenfold vs. Headroom

**Fewer tokens in all six workload totals.** We compared 324 matched requests
across Claude Messages and Codex Responses. The biggest difference came on
Claude's public fixtures: 7,160 tokens instead of 9,964. The closest was Codex
on the same set: 7,106 instead of 7,313.

[![Tokenfold vs matched Headroom: Claude public, mixed and paths used 28.1%, 12.3% and 26.8% fewer tokens; Codex used 2.8%, 4.5% and 3.2% fewer.](docs/assets/tokenfold-comparison.svg)](docs/benchmarks/0.7-comparison.md)

**What counted:** whole request bodies, including unchanged requests, using
`o200k_base`. We excluded Headroom's added retrieval tool and cache marker on
Claude. All **114 changed requests** decoded back to the original parsed data.

We replayed the pre-Select proxy build (`9d0bc0fa`) offline against cached
Headroom captures. This compares input size, not accuracy, cache hits or billing.
[All counts and methodology](docs/benchmarks/0.7-comparison.md) &middot;
[Earlier Headroom and TOON results](docs/benchmarks/history.md#competitive-comparison)

**Looking for model-based compression?** [Tokenfold Select v3](docs/benchmarks/select-v3.md)
ranks whole groups against a question when the context exceeds a budget.
[Compare Select with Kompress v2](docs/benchmarks/history.md#tokenfold-select-v3-benchmarks).
The proxy results above use Core, not Select.

## Build with Tokenfold

Use these commands once the release shown above is available on PyPI and npm. The SDKs run in
process without a proxy or a model download.

### Python SDK

```bash
# CPython 3.11+ in a virtual environment
python -m pip install tokenfold
```

<a id="native-sdk-fitting"></a>

**Python preparation workflow**

```python
import json
from tokenfold import prepare, restore

records = {"answer": 42, "source": "example"}
decision = prepare(records, target_tokens=32, require_target=True)
assert json.loads(restore(decision.output)) == records
print(decision)
```

Set a required budget to prevent output when Tokenfold cannot verify the
target. Use `mode="observe"` to preview savings without applying the rewrite.

### TypeScript / Node.js

```bash
# Node.js 22+
npm install --save-exact tokenfold
```

```js
import { prepare } from "tokenfold";

const decision = await prepare({ answer: 42 }, { targetTokens: 32, requireTarget: true });
console.log(decision.output);
```

See the [Node example](examples/sdk_fit.mjs) and [migration guide](docs/sdk-migration.md).

<details>
<summary>Upgrading an existing SDK integration</summary>

See the [legacy migration guide](docs/sdk-migration-0.6.md) for the old `fit` API.
The npm `tokenfold` CLI executable remains available; `tokenfold/cli` is no longer
an importable JavaScript API.

</details>

[Provider requests, token counting and runnable examples](docs/compression-guide.md#sdk-examples)

<a id="interfaces"></a>

## What can Tokenfold compress?

| Approach | What the model sees | Examples |
| --- | --- | --- |
| Default CLI | Compact JSON or eligible log templates with values inline | API responses, dispatch logs |
| Opt-in inline folding | Repeated keys, prefixes or rows stored once, with a decoder for the original values | JSON columns, paths, search hits, tables |
| Opt-in selection | A subset of the input. Some modes store omissions for later retrieval. | Large arrays, diffs, HTML, build output |

[Formats, presets and recovery](docs/compression-guide.md) &middot;
[Check active features](docs/configuration.md#compression-feature-status)

## Where Tokenfold fits in your stack

**Use MCP when you want the agent to choose.** Registering `tokenfold mcp serve`
exposes tools without routing the client's traffic. Preview a project setup
with `tokenfold init --agent cursor --mcp --dry-run`.

| Client | How to connect | What happens |
| --- | --- | --- |
| Claude Code or Codex | `tokenfold launch claude` or `tokenfold launch codex` | The session routes through the local proxy. Launch your client normally to skip this temporary route. |
| Gemini CLI | `tokenfold launch gemini --dry-run` | Preview routing first. [Match your authentication mode](docs/agent-handbook.md#coding-agents-and-mcp-integration) before launching. |
| Cursor, VS Code, Zed, OpenCode, Kilo, Roo Code and other [MCP hosts](docs/configuration.md#project-mcp-hosts) | `tokenfold init --detect` in a trusted project | Discover clients, then register tools explicitly. The agent chooses when to call them. |

[Setup and removal](docs/agent-handbook.md) &middot; [Provider routing](docs/configuration.md#provider-observation-routes)

For Gemini, Bedrock, LangChain, Strands, LiteLLM and other frameworks,
see [application integrations](docs/agent-handbook.md#application-integrations).

### Drop-in proxy for OpenAI-compatible clients

Start the proxy, then point your client at its loopback address.

```bash
# With the proxy installed:
tokenfold-proxy --upstream https://api.openai.com
```

```python
from openai import OpenAI

# Your client's Authorization header is forwarded to upstream unchanged -
# no credential reconfiguration needed.
client = OpenAI(base_url="http://127.0.0.1:8787/v1")
# Existing calls work unchanged: client.chat.completions.create(...)
```

The proxy listens on loopback (`127.0.0.1:8787`) by default.
By default, supported routes compress eligible tool results without minifying
the surrounding request. Only route credentials to an upstream you trust.

<details>
<summary><strong>Inspect the request path and understand usage counters</strong></summary>

#### Proxy / agent round trip

```mermaid
%%{init: {"theme": "base", "themeVariables": {"fontFamily": "Arial", "fontSize": "15px", "actorBkg": "#f8fafc", "actorTextColor": "#0f172a", "actorBorder": "#94a3b8", "actorLineColor": "#94a3b8", "signalColor": "#64748b", "signalTextColor": "#334155", "activationBkgColor": "#eff6ff", "activationBorderColor": "#2563eb", "sequenceNumberColor": "#ffffff"}, "sequence": {"mirrorActors": false, "actorMargin": 56, "messageMargin": 36}}}%%
sequenceDiagram
    accTitle: Proxy request and response lifecycle
    accDescr: The client sends a provider-shaped request to Tokenfold Proxy, which applies lossless transforms and forwards the compact request with Authorization unchanged. The upstream response returns through the proxy.
    autonumber
    participant C as Client / Agent
    participant P as Tokenfold Proxy
    participant U as Upstream LLM
    C->>+P: Provider-shaped request
    P->>P: Apply lossless transforms
    P->>+U: Compact request + unchanged Authorization
    U-->>-P: Completion / action
    P-->>-C: Response
```

Check `usage_disposition` in the measurement event before interpreting a missing count.
[Routing, streaming and measurement reference](docs/agent-handbook.md#proxy-routing-and-measurement).

</details>

## Measure your own traffic

Run `tokenfold dashboard` while your proxy is running and open the local URL.
Compare the tokens in the original requests with the tokens sent upstream.

![Three local requests: 11,205 tokens before, 7,167 after. Tokenfold saved 4,038 tokens, or 36.0%.](docs/assets/tokenfold-savings.svg)

[View the original dashboard screenshot](docs/assets/tokenfold-dashboard.png).
This demo sent the same sample tool result three times to a mock server.
The counts include the entire request, not just the tool result.

| Question | Where to look |
| --- | --- |
| Is my proxy processing requests? | In the dashboard, check **Processed** under **Since startup**. |
| What did I save this week? | [`tokenfold gain --days 7`](docs/gain.md) reads local history. |
| What latency did the proxy add? | [`tokenfold perf --since 24h`](docs/observability.md#local-latency-percentiles) shows local percentiles. |
| Can I monitor a deployment? | [OpenTelemetry and Grafana](docs/observability.md) cover metrics and dashboards. |

[Native services and containers](docs/agent-handbook.md#deployment-options)

## Safety and limits

- **Savings vary.** A 726-line Rust test run stayed at 15,099 tokens. The
  [repository path example](docs/examples/agent-output.md#fold-a-workspace-listing)
  only shrank with experimental folding enabled.
- **Local processing.** Core runs on your machine. A proxied request still goes
  to the configured upstream. [Observe mode](docs/configuration.md#observe-mode)
  forwards the original unredacted body.
- **Recovery.** Inline folding keeps the data in the prompt. Reversible pruning
  stores omissions locally until expiry. Redacted secrets cannot be restored.
- **Measurement.** Exact decode proves data recovery, not unchanged downstream task accuracy.
  Local token savings do not establish provider billing or cache savings.
  Per-compressor accuracy confidence and isolated live cache comparisons are
  tracked in the [release notes](docs/releases/0.7.0.md).

See [security and offline use](docs/security-model.md), [platform support](docs/platform-support.md),
[limitations](docs/limitations.md), and [troubleshooting](docs/troubleshooting.md).

## Contributing

Found an input that behaves unexpectedly? [Open an issue](https://github.com/snchimata/tokenfold/issues)
with a minimal, sanitized example. For security issues, follow the
[private reporting instructions](SECURITY.md).

## License

[Apache-2.0](LICENSE) &middot; [Contributing](CONTRIBUTING.md) &middot; [Changelog](CHANGELOG.md) &middot; [Demo and launch kit](docs/launch/0.7.0.md)
