<h1 align="center"><img src="docs/assets/tokenfold-hero.svg" width="100%" alt="Tokenfold - More room to code. Less context wasted." /></h1>

<p align="center">
  <a href="docs/releases/0.7.1.md"><img alt="0.7.1 release notes" src="https://img.shields.io/badge/0.7.1-release_notes-13796e"></a>
  <a href="https://github.com/snchimata/tokenfold/actions/workflows/ci.yml"><img alt="CI on main" src="https://github.com/snchimata/tokenfold/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="LICENSE"><img alt="Apache 2.0" src="https://img.shields.io/badge/license-Apache_2.0-314761"></a>
  <a href="docs/platform-support.md"><img alt="Linux, macOS and Windows" src="https://img.shields.io/badge/Linux_%7C_macOS_%7C_Windows-314761"></a>
  <a href="#python-sdk"><img alt="Python 3.11+" src="https://img.shields.io/badge/Python-3.11%2B-314761"></a>
  <a href="#typescript--nodejs"><img alt="Node.js 22+" src="https://img.shields.io/badge/Node.js-22%2B-314761"></a>
</p>

**Use fewer tokens for logs and JSON in Claude Code and Codex.** Tokenfold
compresses repetitive tool results locally with no extra LLM calls by default.

**Building an AI app?** Use the same Rust engine [in process](#build-with-tokenfold) with Python, Node.js or Rust,
connect an [OpenAI-compatible client](#drop-in-proxy-for-openai-compatible-clients)
or expose compression tools through [MCP](#where-tokenfold-fits-in-your-stack).

[Quick start](#quick-start) &middot; [Headroom benchmarks](#tokenfold-vs-headroom) &middot; [Select v3](#select-v3) &middot; [Terminal demo](#terminal-demo)

![A 640-line dispatch log shrinks from 11,520 tokens to 5,790. Decoding restores every byte.](docs/assets/tokenfold-log-savings.gif)

**11,520 to 5,790 tokens (49.7% fewer).** The CLI folded 640 synthetic
dispatch lines and restored every byte. [Reproduce the result](docs/examples/agent-output.md#scale-the-dispatch-log).

## Quick start

<a id="installation"></a>

### Try the CLI locally

[Run Claude Code or Codex](#run-with-claude-code-or-codex) &middot; [Build an app](#build-with-tokenfold) &middot; [Run the examples](examples/README.md)

For the offline demo, install the CLI with **Node.js 22+** on Linux, macOS or Windows x64:

```sh
npm install -g tokenfold
```

Try 50 log entries offline. Only request 43 hit a rate limit (HTTP 429).
No account, API key or checkout required.

```sh
node -e "for (let i = 1; i <= 50; i++) {
  const status = i === 43 ? 429 : 200;
  console.log('worker dispatch complete',
    'request=' + i, 'status=' + status,
    'duration_ms=38 source=internal');
}" | tokenfold inspect --receipt-format text
```

**Our result: 850 to 328 tokens (61.4% fewer).** Tokenfold stored the repeated
text once and kept each request ID and status, including the 429.
Check `saved_tokens` and `savings_pct` in your receipt. Counts can vary by release.

<a id="get-the-cli-and-proxy"></a>
<a id="coding-agents-and-mcp-integration"></a>

### Run with Claude Code or Codex

Agent sessions need **both the CLI and proxy**. If you only have the CLI,
[download a native archive](https://github.com/snchimata/tokenfold/releases/latest)
containing both `tokenfold` and `tokenfold-proxy`.
[Verify the archive](docs/agent-handbook.md#proxy-routing-and-measurement),
then put both executables on your `PATH`.

<details>
<summary>Build from source</summary>

From the repository root, use the [pinned Rust toolchain](rust-toolchain.toml):

```sh
cargo build --release --locked -p tokenfold-cli -p tokenfold-proxy
```

Put `target/release` first on your `PATH`.

</details>

Launch your installed agent:

```sh
tokenfold launch claude
# Or:
tokenfold launch codex
```

Add `--dry-run` to preview routing. Launch the agent normally next time
to skip the proxy. Prefer giving the agent a tool instead? [Set up MCP](#where-tokenfold-fits-in-your-stack).

<a id="benchmark-highlights"></a>

## Tokenfold vs. Headroom

**28.1% fewer input tokens on Claude public fixtures**: 7,160 versus
9,964. Across **324 matched requests**, Tokenfold used fewer tokens in all
six workload totals. The smallest difference was 2.8% on Codex public fixtures.

[![Reduction versus matched Headroom on public, mixed and path workloads: Claude 28.1%, 12.3%, 26.8%; Codex 2.8%, 4.5%, 3.2%.](docs/assets/tokenfold-comparison.svg)](docs/benchmarks/0.7-comparison.md)

**114 of 114 changed requests** decoded to the original parsed data.
The other 210 passed through unchanged.

This offline replay compared Core (`9d0bc0fa`, no Select) with cached Headroom
captures. We counted whole requests with `o200k_base`, excluding Headroom's
added retrieval tool and cache marker on Claude.

[Raw and matched counts](docs/benchmarks/0.7-comparison.md) &middot; [Headroom and TOON history](docs/benchmarks/history.md#competitive-comparison)

### Does a shorter prompt preserve accuracy?

In a separate [BoolQ pilot](eval/phase2.md), Tokenfold minified JSON for
250 yes/no questions. We compared the original and minified inputs on the
same model, not against Headroom.

| Input | Correct answers | Prompt tokens | Completion tokens | Total tokens |
|---|---:|---:|---:|---:|
| Original JSON | 230/250 (92.0%) | 46,797 | 173,897 | 220,694 |
| Tokenfold `json_minify` | 231/250 (92.4%) | 44,793 | 176,975 | 221,768 |

**Prompt tokens fell 4.28%, but total tokens rose 0.49%.** Longer completions
outweighed the prompt savings. The accuracy difference was +0.4 percentage
points (95% interval: -4.13 to +4.92). The pilot could not rule out a drop
of more than two points.

<a id="select-v3"></a>

## Select v3: when the context still won't fit

If a search returns ten different stack traces, removing repeated labels
may not be enough. [Tokenfold Select v3](docs/benchmarks/select-v3.md)
ranks whole passages against your question so you can choose which to send.

| Choose by workload | Core | Select v3 |
| --- | --- | --- |
| Best for | Repeated log fields and structured data | Distinct passages competing for space |
| How it works | Deterministic Rust transforms | A local model scores whole groups against the query |
| Setup | Built into standard launches | Optional CPU or GPU worker |
| Trade-off | Compact input may stay unchanged | Selection can hide useful evidence |

[**Get the CPU model (272 MB)**](https://huggingface.co/snchimata/tokenfold-select-v3/blob/9ea02d77d716aa2c7e781a03975e33c669bce09b/int8/README.md) &middot; [Set up a worker](packages/tokenfold-select-runtime/README.md#experimental-cpu-int8) &middot; [Compare with Headroom Kompress](docs/benchmarks/select-v3.md#headroom-kompress-v2-comparison)

**Select vs. Headroom Kompress:** On eight sample questions, the INT8 hybrid
proxy kept **2,792 of 5,288 tool tokens** versus 2,924 for Kompress.
[See the different recovery policies and answer checks](docs/benchmarks/select-v3.md#hybrid-proxy-replay).

The INT8 model needs no GPU or full checkpoint. Python dependencies are extra.
An [experimental dedicated proxy](docs/configuration.md#experimental-select-v3-ranking-on-a-dedicated-proxy)
can rank eligible prose automatically in reversible token mode with explicit
storage consent. Standard agent launches do not run Select.

## How it works

![Claude Code or Codex sends a request through the local Tokenfold proxy to your configured provider.](docs/assets/tokenfold-workflow.svg)

The proxy processes eligible tool results individually. Standard launches
inspect up to **1 MiB** by default and keep the policy stable for the session.
[Standalone proxies and explicit limits](docs/agent-handbook.md#proxy-routing-and-measurement)
keep their own settings.

<a id="what-changes"></a>

### What changes in a log?

**Which request hit a rate limit?** Request 0043 returned 429 in 38 ms. Tokenfold stores the labels once in template 0 and keeps each request's values together.

| Before: repeated fields | After: template ID and values |
| --- | --- |
| `request=0042 status=200 duration_ms=31` | `0 0042 200 31` |
| `request=0043 status=429 duration_ms=38` | `0 0043 429 38` |

[See the fields labeled](docs/assets/tokenfold-terminal.svg) &middot; [Try the examples](docs/examples/agent-output.md)

<a id="terminal-demo"></a>

## Terminal demo: measure two requests

![Tokenfold gain reports 2,692 tokens saved across two local proxy requests, from 7,490 to 4,798.](docs/assets/tokenfold-live-cli.gif)

**7,490 to 4,798 tokens (35.9% fewer).** We sent the same JSON sample through Claude Messages and Codex Responses to a local test server. All 30 records matched on both routes. The animation replays the commands and actual `tokenfold gain` output.

[Run the demo without provider credentials](docs/examples/terminal.md).

## Build with Tokenfold

Use the Rust engine directly in your app, without a proxy or a model
download. If you have an older SDK, see the [migration guide](docs/sdk-migration.md).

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
decision = prepare(
    records, target_tokens=32, require_target=True
)
restored = restore(decision.output)
assert json.loads(restored) == records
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

const decision = await prepare(
  { answer: 42 },
  { targetTokens: 32, requireTarget: true }
);
console.log(decision.output);
```

See the [Node example](examples/sdk_fit.mjs) and [migration guide](docs/sdk-migration.md).

<details>
<summary>Upgrading an existing SDK integration</summary>

See the [legacy migration guide](docs/sdk-migration-0.6.md) for the old `fit` API.
The npm `tokenfold` CLI executable remains available; `tokenfold/cli` is no longer
an importable JavaScript API.

</details>

[Python, Node.js and Rust quickstarts](examples/README.md) &middot; [Provider requests and token counting](docs/compression-guide.md#sdk-examples)

### Rust

Embed [`tokenfold-core`](crates/tokenfold-core) to prepare requests in process.
The [Rust quickstart](examples/quickstart.rs) compresses a sample OpenAI
request and an API response, then prints token counts and a safety report.

```sh
cargo run -p tokenfold-core --example quickstart
```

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

Use the [standalone proxy binary](docs/agent-handbook.md#proxy-routing-and-measurement)
and point your client at its loopback address.

```bash
# With the proxy installed:
tokenfold-proxy --upstream https://api.openai.com
```

```python
from openai import OpenAI

# Keep your existing API key.
client = OpenAI(
    base_url="http://127.0.0.1:8787/v1"
)
```

The proxy listens on loopback (`127.0.0.1:8787`). On supported routes it
compresses eligible tool results without minifying the surrounding request by default. Only route credentials to an upstream you trust.

[Follow a request through the proxy](docs/agent-handbook.md#proxy-request-and-response).

## Measure your own traffic

Run `tokenfold dashboard` while the proxy is running and open the local URL.
The [dashboard](docs/assets/tokenfold-dashboard.png) counts tokens across
whole requests, not just tool results.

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
  Full per-compressor accuracy validation and isolated live cache comparisons
  are [deferred beyond 0.7.1](docs/releases/0.7.1.md#release-decision).

See [security and offline use](docs/security-model.md), [platform support](docs/platform-support.md),
[limitations](docs/limitations.md), and [troubleshooting](docs/troubleshooting.md).

**Try your own log:** `tokenfold inspect path/to/your.log --receipt-format text`
shows potential savings locally. If it helps, [star Tokenfold](https://github.com/snchimata/tokenfold).

## Contributing

Found an input that behaves unexpectedly? [Open an issue](https://github.com/snchimata/tokenfold/issues)
with a minimal, sanitized example. For security issues, follow the
[private reporting instructions](SECURITY.md).

## License

[Documentation](docs/README.md) &middot; [Apache-2.0](LICENSE) &middot; [Contributing](CONTRIBUTING.md) &middot; [Changelog](CHANGELOG.md) &middot; [Demo and launch kit](docs/launch/0.7.0.md)
