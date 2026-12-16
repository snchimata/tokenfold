<div align="center">

<img src="https://raw.githubusercontent.com/snchimata/tokenfold/main/docs/assets/banner.png" alt="Tokenfold - Expand Ideas. Compress Tokens." width="100%" style="border-radius: 12px; max-width: 100%;" />

<br />
<br />

# TOKENFOLD

<h3>Select what matters. Fit more context.</h3>

<p>
  <strong>Tokenfold Select brings query-aware relevance ranking to your LLM context. Fit complete context groups to a token budget, backed by Core's structural compression and inspectable receipts.</strong>
</p>

<p><em>Python-first SDK. TypeScript alongside it. Rust at the core.</em></p>
<p><em>Prepare text, JSON and provider requests in-process before you send them.</em></p>
<p><em>Select for relevance. Core for structural efficiency. One integrated workflow.</em></p>

<br />

<!-- Badges -->

[![CI](https://img.shields.io/github/actions/workflow/status/snchimata/tokenfold/ci.yml?branch=main&label=tests&logo=github&style=for-the-badge)](https://github.com/snchimata/tokenfold/actions/workflows/ci.yml) [![PyPI](https://img.shields.io/pypi/v/tokenfold?label=PyPI&style=for-the-badge&logo=pypi&logoColor=1f73b7&color=ececec)](https://pypi.org/project/tokenfold/) [![npm](https://img.shields.io/npm/v/tokenfold?label=NPM&style=for-the-badge&logo=npm&logoColor=white&color=CB3837)](https://www.npmjs.com/package/tokenfold) [![Rust](https://img.shields.io/crates/v/tokenfold-core?label=Rust&style=for-the-badge&logo=rust&logoColor=white&color=000000)](https://docs.rs/crate/tokenfold-core/latest) [![License](https://img.shields.io/badge/license-Apache--2.0-blue?style=for-the-badge)](https://github.com/snchimata/tokenfold/blob/main/LICENSE)

</div>

![Terminal demo: historical 0.6 Python fit() code and verified 2,366 to 1,376 token savings on the first fixture.](https://raw.githubusercontent.com/snchimata/tokenfold/a5aafaf9fb48047ed03e42e9cc379de49118b25d/docs/assets/tokenfold-demo.gif)

## Table of contents

[Python quickstart](#quick-start) | [Python preparation workflow](#native-sdk-fitting) | [Select](#tokenfold-select) | [Benchmark highlights](#benchmark-highlights) | [Other integrations](#other-integrations) | [How it works](#how-it-works) | [Core](#tokenfold-core) | [Full results](#measured-results) | [Extended tooling](#extended-tooling) | [Safety and auditability](#safety-and-auditability) | [Reproduce the results](#reproduce-the-results) | [Contributing](#contributing) | [License](#license)

> **Built for:** Python, TypeScript, and Rust developers and AI teams fitting
> JSON, tool definitions, and grouped context into LLM requests. Coding-agent,
> CLI, and proxy integrations use the same underlying Core engine.

## Quick start

### Python SDK

The 0.7 development SDK supports CPython 3.11+ and prepares text, JSON values and provider request bodies
in-process. It does not send requests, launch the CLI, or download models. Use the
0.7 wheel built from this branch to try the API below; the older published API is
documented in the [0.6 migration guide](docs/sdk-migration-0.6.md).

<a id="native-sdk-fitting"></a>

### Python preparation workflow

```python
import json
from tokenfold import prepare, restore

records = {"answer": 42, "source": "example"}
decision = prepare(records, target_tokens=32, require_target=True)
assert json.loads(restore(decision.output)) == records
print(decision)
```

JSON stays ordinary JSON by default; choose `representation="folded"` only for
consumers you have validated. An unmet or unknown required budget raises
`BudgetError` without releasing an output. Local counts are not provider usage
or billing counts. Use `mode="observe"` for the original plus projected savings.

Low-level local tools live under `tokenfold.lowlevel`:

```python
from tokenfold.lowlevel import count, detect

assert detect(b'{"answer":42}') == "json"
assert count("plain text").basis == "exact"
```

See the [Python example](examples/sdk_fit.py) and [0.7 migration guide](docs/sdk-migration.md).

<a id="tokenfold-select"></a>

## Tokenfold Select

**When structure ends, rank what matters.** [Tokenfold Select v3][tokenfold-select]
is an experimental Apache-2.0, 149.6M-parameter joint-group Ettin scorer.
Core remains model-free and neither loads nor invokes Select. The historical 0.6
workflow uses the separate [tokenfold-select-runtime](packages/tokenfold-select-runtime/README.md)
and requires explicit CPU/FP32 or CUDA/BF16 setup and client consent. Provisioning
and model-assisted selection are not part of the 0.7 Beta 1 public API. See the
[0.6 instructions](docs/sdk-migration-0.6.md#explicit-select-provisioning-and-consent)
to reproduce that workflow and the [benchmark notes](#tokenfold-select-v3-benchmarks)
for its qualification limits.

**CPU without the full checkpoint:** [Download Select v3 INT8](https://huggingface.co/snchimata/tokenfold-select-v3/blob/9ea02d77d716aa2c7e781a03975e33c669bce09b/int8/README.md)
(272 MB of model files) or [configure the experimental proxy](packages/tokenfold-select-runtime/README.md#experimental-cpu-int8).
Standard agent launches do not enable model inference.

## Benchmark highlights

Saved fixture results, not universal savings or downstream quality guarantees:

| Scope | Measured result | Limits and evidence |
| --- | --- | --- |
| 0.7 native JSON default | **37.9% fewer local tokens** | 30-record API response, 3,812 -> 2,366; whitespace only, no decode needed |
| 0.6 structural compression (historical) | **63.9% on the API response, lossless** | Legacy folding, not the 0.7 JSON default; exact JSON-value recovery |
| 0.6 Core vs. Headroom (historical) | **6/6 fixture wins**, 13,071 -> 8,715 tokens (**33.3% saved**) | Saved 0.6 generic-JSON paths; Tokenfold recovered 6/6 exactly, Headroom matched 4/6 |
| 0.6 Tokenfold JSON vs. TOON 4.1.1 (historical) | **7/7 fixture wins**, 12,776 vs. 14,841 tokens | 13.9% fewer tokens than TOON in this corpus; both paths round-trip |
| Opt-in, recoverable pruning | **Up to 96.3% fewer tokens (showcase)** | A 100-row heterogeneous feed; omitted rows stored behind local `$tf_ref` handles, not lossless inline compression |

These structural counts use exact `o200k_base` accounting. Inputs and provenance
live in [the metric manifest](tests/fixtures/readme_metrics.json); see
[full comparisons and methods](#measured-results) and the
[pruning showcase](#recoverable-lossy-pruning). Under the 0.6 low-level default,
the bundled 30-record API response fell from 3,812 to 1,376 tokens, a **63.9% reduction**.
The historical **67.6%** result
is a 50-record CHANGELOG measurement without a versioned source fixture; it was
not reproduced in the SDK rerun and is not used in the headline.
The old tool-schema result is also excluded: the 0.6.2 CLI rerun did not match it.

To reproduce the compression rows, check out each manifest build's source commit
in a clean directory, verify the Cargo.lock and fixture SHA-256 hashes, then run
its build and inspection commands from the root. Use a fresh user profile with
`TOKENFOLD_ANALYTICS_ENABLED=false`. Before changing a fixture, tokenizer,
compression default or published count, rerun the affected rows and update the
manifest, README and evidence together. Keep historical builds pinned; never
replace a missing input with a similar one.

In the [saved downstream-answer diagnostic](#sdk-downstream-answer-diagnostic),
column-only JSON folding matched compact JSON at **8/8 correct with 27.4% fewer
provider prompt tokens**. The original fold scored 6/8. Select matched all 16/16
baseline answers on eight synthetic tasks. These are small development
diagnostics, not representative quality or Select qualification.

## Other integrations

Python is the primary SDK onboarding path. TypeScript is supported alongside it;
CLI, MCP, proxy, and Rust are alternative entry points, not Python prerequisites.
[Choose an integration and preserve prompt prefixes](docs/integrations.md).

<a id="installation"></a>

### Interfaces

| Interface | Install / setup | Primary use case |
| --- | --- | --- |
| Python | 0.7 wheel from this branch | In-process SDK; start above |
| TypeScript / Node.js | 0.7 package and its matching native addon | In-process SDK and npm CLI launcher |
| MCP | `tokenfold mcp serve` | Coding agents and editors; install the CLI first |
| CLI | `cargo install tokenfold-cli` | Files, stdin, and shell workflows |
| Proxy | `cargo install tokenfold-proxy` | Existing OpenAI-compatible clients |
| Rust | `cargo add tokenfold-core` | Native embedding |

### TypeScript / Node.js

Node >=22. The 0.7 SDK works in-process and does not require Python or a running
proxy. Use a packed 0.7 package and its matching platform addon for the API below.
The npm `tokenfold` CLI executable remains available; `tokenfold/cli` is no longer
an importable JavaScript API.

```js
import { prepare } from "tokenfold";

const decision = await prepare({ answer: 42 }, { targetTokens: 32, requireTarget: true });
console.log(decision.output);
```

See the [Node example](examples/sdk_fit.mjs) and [migration guide](docs/sdk-migration.md).

### Coding agents and MCP integration

Coding agents can exhaust context limits on large shell outputs. Tokenfold runs as a
stdio MCP server exposing `tokenfold_compress`, `tokenfold_inspect`,
`tokenfold_detect`, `tokenfold_retrieve`, and `tokenfold_stats`, with pre-configured filters for Git
status, diffs, build output, and test logs before they consume agent context.
For clients that support custom headers, the proxy also offers
[opt-in Streamable HTTP on loopback](docs/configuration.md#mcp-over-loopback-http).
In a trusted project, run `tokenfold init --detect` to list likely hosts
without starting them. For [project MCP configuration](docs/configuration.md#project-mcp-hosts)
in Cursor, Gemini CLI, Kilo, OpenCode, Qwen Code, Roo Code, VS Code or Zed,
preview first: `tokenfold init --agent cursor --mcp --dry-run`.

For Claude Code or Codex:
[Codex installation options](docs/configuration.md#durable-codex-configuration)
also support a user-level registration and an explicit local proxy route:

```bash
tokenfold init --agent claude-code
tokenfold doctor --agent claude-code
tokenfold uninit --agent claude-code

# Or register in the current Codex project:
tokenfold init --agent codex --mcp --dry-run
tokenfold init --agent codex --mcp
tokenfold uninit --agent codex
```

`tokenfold init --agent claude-code` adds a project-scoped `.mcp.json` entry without reformatting
other settings. Use `--dry-run` to preview the change without writing or printing the config.
It checks for existing transaction conflicts but does not reserve files or guarantee write access.
`uninit` restores the original bytes if the file is unchanged; if you edited other settings,
it removes only Tokenfold's unchanged entry. It refuses edited or manually configured entries.
If the config existed before installation but is now missing, `uninit` leaves it absent and
keeps the recovery files.
The ownership manifest and original backup are stored under Tokenfold's data directory; keep
that directory private, since the backup may contain credentials. `uninit --all` applies only
to supported, owned integrations in the current project. `tokenfold doctor --agent claude-code`
checks the entry. `tokenfold doctor` probes up to four local proxy candidates from the data
directory without reporting their upstream destinations; an empty list is inconclusive.

To register a locally installed [Serena](https://github.com/oraios/serena)
server alongside Tokenfold, preview `tokenfold init --companion-mcp serena --dry-run`
(Claude Code) or add `--agent codex`. See [companion installation](docs/configuration.md#serena-companion)
before applying it in a trusted project.

Use `tokenfold doctor --all --json` for both diagnostic targets, or
`tokenfold doctor --agent codex` for just Codex. This checks the current
project's Claude MCP and output-hook ownership, reports project and user Codex
installation ownership in JSON, and looks for Codex
`tokenfold` provider leftovers separately from a manual MCP registration.
It never repairs agent files. `sessions.stale` counts valid run records
whose owner lock was available, not confirmed dead processes. Unverified
registrations are not proof that a proxy stopped.

The base URL is a routing hint from the current environment, supported
Codex settings or the direct API default, not a running agent's private
arguments. Custom hosts, credentials, nonstandard paths and conflicting
overrides are withheld. `verified_proxy` requires an exact HTTP loopback
address match in the verified registry; doctor never contacts a configured
upstream to test routing.

`tokenfold_inspect`
is side-effect-free (never returns a modified payload). `tokenfold_detect` takes a
`content` string and returns only its `kind` (for example, `code:rust`), without
compressing or persisting the input. `tokenfold_retrieve`
retrieves by hash or marker (report references are reserved but not yet
resolvable). See
[`docs/configuration.md`](docs/configuration.md) for tested MCP JSON/TOML and every environment
override. Trusted filters for Git, build, and test output
are available through `tokenfold filters list`.

`tokenfold tools doctor` checks `PATH` for optional [ast-grep](https://ast-grep.github.io/guide/quick-start.html),
[Difftastic](https://difftastic.wilfred.me.uk/) (`difft`), and [scc](https://github.com/boyter/scc).
Use `--json` for a map of availability booleans. Missing tools are not an error.
This diagnostic does not run the tools, resolve their versions, or install anything.

For manual setup, run `tokenfold launch --print-setup cline`. Replace
`cline` with `continue`, `cursor`, `zcode`, or `antigravity` (CLI, Gemini API
key mode). The JSON contains a proxy command as an argument list, the
client base URL and the relevant host setting. It does not inspect, start
or configure the host. Review the upstream, start the proxy yourself,
and verify the listener is yours before entering credentials in the host.
These are configuration guides, not tested client versions. Remote clients
cannot reach your loopback listener; do not expose it to work around that.

List the supported launch targets or preview a session through a local proxy:

```bash
tokenfold launch --list
tokenfold launch claude --dry-run --1m --tool-search auto:5
tokenfold launch claude -- --continue
tokenfold launch claude --mcp -- --continue  # session-only retrieval tools
tokenfold launch codex --dry-run -- exec --json
tokenfold launch codex -- exec --json "Summarize the working tree"
tokenfold launch codex -- -- "Summarize the working tree"
tokenfold launch codex -- resume --last "List the open questions"
```

The JSON preview lists only Tokenfold-managed environment and argument values;
it counts other arguments without printing them. It writes no files, reads no
agent credentials, and shows port `0` as the OS-assigned port placeholder unless
`TOKENFOLD_PORT` is set. Claude's existing `ENABLE_TOOL_SEARCH` wins over the
launcher flag. The Codex preview shows the built-in OpenAI API route, not a
custom provider or a ChatGPT sign-in route. Put `exec` or `e` immediately after
Tokenfold's `--` to preview the matching subcommand overrides, including
the ephemeral credential store. The preview shows the loopback proxy variables
Tokenfold sets, not their inherited values or your API key. Use Codex's own
`--` before a literal prompt that resembles a CLI option.

Add `--quiet-env` before `--` to set `NO_COLOR=1`, `PAGER=cat`, `GIT_PAGER=cat`,
`CARGO_TERM_PROGRESS_WHEN=never`, `NPM_CONFIG_PROGRESS=false`, and `PIP_PROGRESS_BAR=off`
only for the launched agent and its children. `--dry-run` shows those overrides;
without the flag, the agent inherits these variables as usual.

For OpenAI-compatible local CLI sessions, set the credential in the parent
environment, not on the command line. Preview with `--dry-run` before `--`.
The launcher sets the route only on the child; it does not edit agent settings.

| Target and reference version | Parent variables | Example |
| --- | --- | --- |
| [Aider 0.86.2](https://aider.chat/docs/llms/openai-compat.html) | `OPENAI_API_KEY` | `tokenfold launch aider -- --model openai/gpt-4o-mini` |
| [Goose 1.63.0](https://github.com/aaif-goose/goose/tree/v1.63.0) | `OPENAI_API_KEY` | `tokenfold launch goose -- run --model gpt-4o --no-session --text "Explain this project"` |
| [OpenHands 1.16.0](https://github.com/OpenHands/OpenHands-CLI/tree/1.16.0) | `LLM_API_KEY`, `LLM_MODEL=openai/gpt-4o-mini` | `tokenfold launch openhands` |

Use trusted projects and clean local profiles. Aider sets its own environment
from project files; Tokenfold sets both OpenAI base variables and
`AIDER_OPENAI_API_BASE` to the proxy's `/v1`. Goose supports `run` with the
OpenAI provider and a Chat base path; the client can select Responses by model.
OpenHands gets `--override-with-envs` and `LLM_BASE_URL` for local TUI or
headless use, not cloud or server commands. Native configuration, other
providers and tools can still bypass this route. These targets are not a
network sandbox. Check proxy traffic before relying on routing. The launcher
accepts only the OpenAI origin or a numeric loopback HTTP test origin for them.

For Claude Code 2.1.337 on [Microsoft Foundry or Vertex AI](docs/deployment.md#claude-code-cloud-routes),
preview `tokenfold launch claude-foundry --dry-run` or
`tokenfold launch claude-vertex --dry-run` with the cloud identifiers set.
These variants do not use Claude subscription routing.

Three more experimental, single-prompt launchers use temporary profiles.
Preview with `tokenfold launch <agent> --dry-run`. Keep credentials in the
parent environment, never in arguments. Use only trusted projects: native
agents and their tools are not sandboxed.

| Target | Parent credentials | Example |
| --- | --- | --- |
| [Grok Build 1.0.112](https://docs.grok.com/build/settings/reference) | `XAI_API_KEY` | `tokenfold launch grok -- "Explain this project"` |
| [Factory Droid 1.33.0](https://docs.factory.com/model-independence/byok) | `FACTORY_API_KEY` and `OPENAI_API_KEY` | `tokenfold launch droid -- "Explain this project"` |
| [Hermes Agent 0.19.0](https://hermes-agent.nousresearch.com/docs/) | `OPENAI_API_KEY` | `tokenfold launch hermes --mcp -- "Explain this project"` |

Grok uses the native model unless you supply `--model`. Droid and Hermes
default to `gpt-4o-mini`. See [routing and retrieval](docs/configuration.md#single-prompt-agent-routing)
before selecting a custom upstream. Named local checks are not live
qualification; Factory authentication remains unverified.

For **GitHub Copilot CLI 1.0.110**, use a trusted project and an OpenAI
provider key in `COPILOT_PROVIDER_API_KEY`, not a GitHub subscription token.
Preview with `tokenfold launch copilot --dry-run`. This is a
[passthrough-only BYOK route](docs/configuration.md#copilot-cli-byok):
accepted bodies reach the provider unchanged, with no compression savings.

Three additional experimental launch routes use fixed model settings. Check
`tokenfold launch <agent> --dry-run` first. Native qualification is pending;
use trusted profiles and verify routing before sending sensitive input.

- `kimi` (Kimi CLI 1.52.0) uses `KIMI_API_KEY`, `kimi-k2.5` and the Moonshot
  API at `https://api.moonshot.ai`, not subscription login. The launcher
  supplies a clean inline config; global MCP settings can still apply.
- `vibe` (Mistral Vibe 3.2.3) uses `MISTRAL_API_KEY`, `mistral-large-4-0`
  and `https://api.mistral.ai`. It supplies the provider and model in the
  child environment and disables shared app-server reuse.
- `omp` (Oh My Pi 19.6.0) uses `OPENAI_API_KEY` and `gpt-4o-mini` with the
  OpenAI API. It points `PI_CODING_AGENT_DIR` at a dedicated `omp` directory
  inside Tokenfold's data directory. Each launch temporarily installs
  `models.yml` there with a key reference, never the key. The launcher
  restores the prior bytes or removes its file on exit and refuses to
  overwrite concurrent changes. The next launch recovers interrupted edits.
  Agent state may persist there even with a stateless **proxy**.

For Gemini CLI **0.73.0**, use a trusted project and an authentication
mode that matches the CLI settings. Preview with `tokenfold launch gemini
--dry-run`. Pass native flags after `--`, for example
`tokenfold launch gemini -- -m gemini-2.5-flash`.

- Select Gemini API key authentication in Gemini CLI first and set
  `GEMINI_API_KEY`. Without that selection, 0.73.0 can infer gateway auth
  from a custom base URL and reject headless runs. The launcher sets `GOOGLE_GEMINI_BASE_URL` only for
  the child and forwards to `generativelanguage.googleapis.com`.
- With `GOOGLE_GENAI_USE_VERTEXAI=true`, set `GOOGLE_CLOUD_LOCATION` to
  `global` or a region such as `us-central1`, and provide `GOOGLE_API_KEY`
  or a Google Cloud project and application default credentials. The launcher
  sets `GOOGLE_VERTEX_BASE_URL` and selects the matching Vertex endpoint.

The proxy uses the Gemini provider label. Stable mode passes requests through
unless the client supplies a session ID. Neither route edits Gemini configuration. Google Account sign-in and
Cloud Shell are not supported. Host settings and explicit proxy overrides
can bypass routing; the launcher is not a network sandbox. For Antigravity,
use `tokenfold launch --print-setup antigravity` for manual instructions.

OpenCode **1.19.6** uses an OpenAI-compatible provider named `tokenfold`.
For example, preview the generated route before starting a session:

```bash
tokenfold launch opencode --model gpt-4o-mini --extra-model gpt-4o --dry-run
tokenfold launch opencode -- --help
```

Use a trusted project and set `OPENAI_API_KEY` in the environment. The
generated config references the variable, not its value. The default model is
`gpt-4o-mini`; repeat `--extra-model` for additional model IDs. By default
Tokenfold sets `OPENCODE_CONFIG_CONTENT` only for the child. Unset both
`OPENCODE_CONFIG_CONTENT` and `OPENCODE_CONFIG` before launching. OpenCode
still loads its own settings and plugins; this is not a sandbox.

`--standalone` instead points `OPENCODE_CONFIG` to a temporary
`.opencode/tokenfold.json`. This replaces any existing regular file there
for the session. Do not edit it concurrently. The launcher restores the
original bytes on exit or on the next standalone launch after a crash,
using the same project and Tokenfold data directory. If the file changed,
it keeps the recovery backup rather than overwriting edits. This transaction
uses disk even with a stateless proxy.

Codex live launch requires the native Codex CLI **0.147.0** on `PATH`, an
explicit `CODEX_API_KEY`, and no `CODEX_ACCESS_TOKEN`. Interactive use requires
a terminal and an existing native Codex API-key login with the same key.
Tokenfold checks the login type without changing it; the proxy rejects a
different key before sending anything upstream. The interactive launcher
supports `resume --last`, `--no-alt-screen`, `--model`, and
`--sandbox read-only|workspace-write`. For an initial interactive prompt, put
Codex's literal `--` after Tokenfold's own `--`, as shown above.
Use native `--` after `resume --last` as well if the prompt resembles a command.

For non-interactive use, put `exec` (or `e`) immediately after Tokenfold's
`--`. That mode also supports `--json`, `--ephemeral`, and
`--skip-git-repo-check`; put `--sandbox` before `resume --last`, if used.
Use Codex's `--` for a literal `review` or `help` prompt.
Tokenfold starts a stateless loopback proxy for that command, checks the
launch bearer before forwarding requests, and closes the proxy when Codex exits.
The launcher does not rewrite saved Codex credentials or session history. It
uses the built-in OpenAI route over HTTP/SSE; ChatGPT sign-in, managed auth,
custom routes, operator route headers, and WebSocket relay are
not supported by this launcher path. The only alternate upstream accepted by
live Codex launch is numeric loopback HTTP for local testing; use a synthetic
key there. The launcher is not a network sandbox.

Claude live launch requires the native `claude` executable on `PATH` and
`tokenfold-proxy` beside `tokenfold` or on `PATH` when starting a new proxy.
On Windows, if no `claude.exe` is on `PATH`, Tokenfold also looks beside
`claude.cmd` for `node_modules/@anthropic-ai/claude-code/bin/claude.exe`.
It runs the native executable directly, never the batch wrapper.
By default, the launcher routes Claude through the child environment and leaves
Claude settings alone. It closes its own proxy when the agent exits. It can
instead reuse an independently running proxy when its locked
run record and live `/health` agree on identity, version, preset, exact upstream,
and client usage mode. Claude launch selects `uncompressed` in the proxy to help
its compaction loop, without changing recorded provider billing. A reused proxy
keeps its own settings and stays running. Without a match, the launcher asks the
OS for a port unless `TOKENFOLD_PORT` pins one.
`--stateless` skips reuse and keeps proxy state in memory. `--upstream` selects
an alternate origin; plain HTTP is accepted only for numeric loopback addresses.
Only select an upstream you trust with your provider credentials.
Live launch currently supports Claude's direct API mode, not its alternate
cloud-provider backends.

For a trusted project that needs file-based routing, run
`tokenfold launch claude --project-settings --dry-run` from the project root.
Remove `--dry-run` to temporarily add `env.ANTHROPIC_BASE_URL` in
`.claude/settings.local.json`. This affects **all Claude sessions in that
project** while active. Use only with local settings enabled; do not run
other sessions or edit settings during the launch. An existing route is
not overwritten. The launcher restores the original bytes on exit. After
a crash, rerun with `--project-settings` using the same Tokenfold data
directory before opening Claude again. If the file changed, Tokenfold
refuses to overwrite it. The recovery backup can contain private settings;
`--stateless` applies to proxy state, not this backup.

<br />

### Drop-in proxy for OpenAI-compatible clients

Start the local proxy once, then point an existing client at it. The proxy
forwards provider-shaped requests to a configured upstream and applies Core's
lossless transforms before forwarding.

```bash
cargo install tokenfold-proxy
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
Provider envelopes are minified, not columnar-folded.

Works out-of-the-box with any client or framework that accepts a custom base URL
(LangChain, LlamaIndex, LiteLLM, Instructor, or direct HTTP clients).

<details>
<summary><strong>Proxy routing, streaming, and stderr telemetry details</strong></summary>

Starting with 0.7, GitHub Releases provide a checksummed `tokenfold-<target>.tar.gz`
with both executables. Verify the archive against the release's `SHA256SUMS`.
For a release with published archive attestations, use the installer from the same
explicit tag: `bash ./install.sh v0.7.0` on Linux or macOS, or
`& .\install.ps1 -Tag v0.7.0` on Windows x64 (replace the tag with your release).
They require curl 8.4 or later and system tar, and verify the archive SHA-256
before unpacking. If a supported GitHub CLI is
installed, they also require its [archive attestation verification](https://cli.github.com/manual/gh_attestation_verify)
to pass for that tag and release workflow. Online verification requires GitHub
CLI authentication (`gh auth login` or `GH_TOKEN`), even for a public repository;
without `gh`, the warning means only
the checksum was verified. A failed attestation is never ignored.

[Explicit CLI updates](docs/platform-support.md#explicit-cli-updates):
`tokenfold update --dry-run` shows the channel without network access.
Only `--yes` authorizes installation.

The installers print the versioned directory containing both executables and do
not edit `PATH`, shell profiles, or existing installs. Use trusted private install
and temporary directories (`TMPDIR` on Unix, `TEMP` on Windows) with trusted
ancestors. Installing identical bytes again is a no-op; a directory with different
or unmanaged files is left alone. On Unix, installations of the same version
are serialized by an empty lock directory. If interrupted, remove that directory
only after confirming no installer is active. Do not edit the install root
concurrently with installation.

Python and Node packages are distributed through PyPI and npm; the native npm
build artifacts are not duplicated on the GitHub release page. To install the
proxy through npm, install the matching
`@tokenfold/cli-*` platform package directly, then run `npx --no-install tokenfold-proxy --version`.
For example, on Linux x64 use `npm install @tokenfold/cli-linux-x64`.
If a script downloads the standalone `tokenfold-<target>` or Windows `.exe`
from the latest release, switch it to the matching `tokenfold-<target>.tar.gz`,
check it against `SHA256SUMS`, and extract the CLI from the archive. Previously
tagged downloads are unchanged.
The Linux AppImage also includes the proxy. Verify it with `SHA256SUMS`; the
`.zsync` auto-update files remain available. Pass `tokenfold-proxy` as the first
argument, for example `./tokenfold-<version>-anylinux-<arch>.AppImage tokenfold-proxy --version`.

The proxy listens on `127.0.0.1:8787` by default. Non-loopback binds require
`--allow-non-loopback-bind` and a distinct
proxy token loaded from `--token-file` or `TOKENFOLD_PROXY_TOKEN`. Remote clients
send it in `X-TokenFold-Proxy-Token`; it is never forwarded. For remote access,
use an authenticated TLS gateway and [network isolation](docs/deployment.md#native-service);
the proxy listens over HTTP.
`--allow-unauthenticated-bind` is an explicit escape hatch for trusted gateways.
An ingress that connects over loopback must authenticate clients itself: the
proxy trusts the actual socket peer, not the original client claimed by ingress
headers. Set request size limits and read timeouts at the ingress. A refusal
with an unread upload closes the connection without waiting for the full body.
Only loopback Host values are admitted by default. Add each intended hostname
or address with repeatable `--allowed-host`. Browser calls to control routes
must be same-origin over direct HTTP; use non-browser clients for control routes
behind HTTPS ingress. Forwarded-address headers are ignored and stripped on the
way upstream; provider `Authorization` is passed through separately. Only
chat-shaped JSON bodies (a non-empty `messages` array) on `/v1/chat/completions`
and `/v1/messages` are eligible for compression. Other provider paths preserve
the input bytes except for standard redaction of secret-shaped content in
chat-shaped JSON when compression is enabled and not bypassed. Requests outside the local
control routes forward upstream with the incoming path appended to the selected
base URL, so point OpenAI-shaped clients at `<bind>/v1`. For a provider with a
base path, put that prefix in the destination URL rather than the client's
local URL. Use `--upstream` for the default and repeat
`--route PREFIX=URL[,name=N]` to select other trusted destinations by path.
The longest matching whole path prefix wins; clients cannot supply a
destination. See [trusted upstream routing](docs/configuration.md#trusted-upstream-routing).
HTTPS checks certificates and hostnames against bundled Mozilla and system
roots. Use a host-managed `--ca-bundle` to add a private CA without turning off
verification. See [upstream TLS trust](docs/configuration.md#upstream-tls-trust).
`--observe` measures potential savings while sending the original body unchanged,
including any secrets it already contains. See [observe mode](docs/configuration.md#observe-mode).
Provider requests with a non-identity `Content-Encoding` are forwarded unchanged
without body inspection, with `X-TokenFold-Skip-Reason: content_encoding` on the
response.
When provider compression is enabled and not bypassed, malformed
`application/json` and `+json` requests skip compression and retrieval. The proxy
forwards the bytes apart from mandatory secret redaction and sets
`X-TokenFold-Skip-Reason: invalid_json`. This does not apply to JSON streams such as NDJSON.
If optional compression panics and unwinds, the worker keeps serving and forwards the
baseline after mandatory redaction, with `X-TokenFold-Skip-Reason: compression_panic`.
If mandatory redaction cannot produce a non-growing payload with the same JSON
structure, the proxy returns an error rather than forwarding unchecked bytes.
When provider compression is active, Anthropic assistant thinking blocks keep
their original bytes. If a mandatory mask would change a thinking block, the
proxy rejects the request locally with HTTP 422 rather than forwarding either
the unmasked credential or an invalid signed block. Other fields still undergo
normal redaction, and eligible tool results can still be compressed.
The request-body limit defaults to 100 MiB and is configurable with
`--max-body-bytes`. After admission, bodies over the limit are refused with HTTP
413 and `X-TokenFold-Skip-Reason: oversized` without forwarding them. The limit
is per request, not a process memory budget: each busy worker can buffer a body
and compression can allocate more. Set a lower `--max-body-bytes` and
`--workers` for memory-constrained deployments.

**Capacity and shutdown.** By default, the proxy runs twice as many workers
as available CPUs (4-16 workers). `--queue-capacity` defaults to twice the
worker count. A full queue or a 30-second wait for a worker returns HTTP 503
with `Retry-After: 1`. Bodyless GETs to `/livez`, `/readyz` and `/health`
bypass the worker queue; a healthy response does not mean capacity is free.
On Unix, SIGINT or SIGTERM stops new admissions and rejects queued work.
Active requests have up to `--shutdown-timeout-secs` (default 10 seconds)
to finish before the proxy forces exit with code 6.

The local `POST /v1/compress` endpoint shares format detection with the CLI and
MCP. Pass `{"format":"json","content":"{\"items\":[1,2]}"}` to select generic JSON
explicitly. Chat `messages` cannot use the generic format because generic folds
may change the array shape.
Malformed JSON inside `content` is returned with the same skip reason, after
secret redaction. A malformed outer API request still returns HTTP 400.
Set `X-TokenFold-Preset` (`conservative`, `balanced`, or `aggressive`) or
`X-TokenFold-Target-Tokens` (a nonnegative integer) for a single request. These
headers override the proxy defaults but never reach the provider. Explicit
`preset` and `target_tokens` fields on `/v1/compress` take precedence over them.
An effective control header must contain a single valid value.

`/health` reports whole seconds since proxy initialization (`uptime_secs`) and the
configured forwarding `mode` (`compress`, `observe`, or `passthrough`). A request
may still bypass compression. Only the explicit Claude service launch reports
`service_profile: "claude"`; this is a label, not proof of service ownership.

`/health` and `/stats` expose the same `feature_digest` for the host's default
Chat Completions forwarding policy. Forwarded responses carry
`X-TokenFold-Feature-Digest`; compare it with `feature_digest` in the terminal
measurement event. Request overrides and the client bypass can change that
digest. Payloads and upstream outcomes do not. The local `/v1/compress` route
uses the digest from its own compression receipt in the same response header.

Requests must use a slash-prefixed path and an optional query; ambiguous paths
return HTTP 400.
`--upstream-timeout-secs` covers the whole exchange, including unbuffered
SSE. The default is 300 seconds standalone or 660 seconds for a proxy
started by `tokenfold launch claude`. A connect, response-header or body
timeout before delivery returns HTTP 504. Once streaming starts, a timeout
ends the stream without changing the status. See [phase limits](docs/configuration.md#upstream-timeouts).

The proxy returns the upstream status, body,
and `Retry-After` header without following redirects or retrying by default.
See [opt-in upstream retries](docs/configuration.md#upstream-retries). It buffers ordinary responses
with a known length up to 1 MiB and streams larger responses. Other upstream
transport failures before response delivery return HTTP 502.
HEAD, 204 and 304 responses end at the headers. The proxy records them as completed
with no provider usage and preserves a known representation length on HEAD and 304.
The proxy omits `Accept-Encoding` from upstream requests. If an upstream still
returns encoded content, the proxy forwards it unchanged and omits usage measurement.

Errors generated by the proxy handler use `Content-Type: application/json`
and the shape `{"error":"message"}`. Use the HTTP status, not the message text,
to decide how to handle the error. Upstream responses and typed retrieval outcomes
such as `missing` and `over_budget` keep their own bodies. If a stream fails after
its headers were sent, the proxy cannot replace it with a JSON error.
The HTTP parser can also reject a request before it reaches the proxy handler.
At startup, argument parsing failures and unsupported presets exit with status 2,
rejected upstream or proxy admission settings exit with 5, and failure to bind
the listener exits with 6. Startup diagnostics go to stderr.

Every forwarded request also emits exactly one measurement event on stderr, as
a single JSON line (`tokenfold.measurement {...}`, schema 1.1 from
`tokenfold_core::measurement`): the request id, a hashed
`X-TokenFold-Session-Id` when the client sends one, the requested model's
tokenizer resolution, the local before/after counts with their estimator, the
provider's own `usage` when it reports any (streamed SSE or buffered JSON,
merged snapshot by snapshot), a signed local-versus-provider delta, and how the
attempt ended. `completion: completed` describes the transfer, not whether the provider returned
a success status. `upstream_status` is omitted if the proxy never received a response.
Access logs use fixed route labels rather than raw paths or queries. The proxy
hashes secret-shaped or oversized client request IDs and omits model names
that match the same secret screen or exceed 128 bytes. Startup and health expose
only the upstream hostname, or a fixed label if it matches the secret screen.
Local counts for Claude and Gemini requests are labeled as estimates
(`estimator.is_exact: false`). Provider-reported `usage` is kept separate.
`auth_kind` records only the kind of provider credential header seen: `none`,
`bearer`, `basic`, `api_key`, `multiple`, or `other`. It does not include values,
query credentials, or the proxy's own access token, and does not indicate whether
the provider accepted the credential.
When reported, cache reads, cache writes (including Anthropic's one-hour subtotal),
and reasoning tokens appear as separate counters. These do not change existing
prompt, completion, or total counts. For Anthropic, the reported prompt count is
uncached input, so the local delta is not a comparison against full provider input.
Duplicate JSON keys, invalid counter types or conflicting aliases make usage
malformed, even if an earlier streaming update looked valid.
A provider that reports no usage, or a body whose usage
cannot be read cleanly, records `usage_disposition: absent|malformed|oversized` with a
`null` count rather than a zero -- and never changes what is forwarded.

</details>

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

### CLI and low-level Python

For files and stdin, install the CLI with `cargo install tokenfold-cli` or use a
[checksummed GitHub Release](https://github.com/snchimata/tokenfold/releases/latest):

```bash
tokenfold simulate payload.json --format json
tokenfold inspect payload.json --format json
tokenfold compress payload.json --format json --output payload.compact.json
```

`simulate` uses the local SDK's lossless Observe planner and prints one JSON
report without emitting a payload, writing state, or contacting a provider.
See the [SDK simulation guide](docs/sdk-migration.md#simulate-without-sending-or-storing-a-payload)
for provider formats and report fields.

`tokenfold output-savings --from-log holdout.jsonl` compares externally
recorded conversation-level output-token totals. See the
[offline holdout format and evidence requirements](docs/output-savings.md).

In 0.7, `tokenfold detect payload.json` prints the detected content kind without
rewriting or storing the input. Omit the filename to read from stdin.
Python and Node expose the same read-only `detect()` function (for example,
`detect('{"x":1}')` returns `"json"`). Pass bytes to classify non-UTF-8 data
without decoding it first.
`tokenfold benchmark` includes format detection in its elapsed time when the
format is automatic; pass an explicit `--format` to time compression without detection.

Install an executable named `tokenfold-<name>` on your `PATH` to add a CLI
command. For example, `tokenfold report-export --format csv` runs
`tokenfold-report-export` with the same arguments and returns its exit code.
Built-in commands and aliases always take priority. Use an executable file on
Unix or a native `.exe` on Windows; batch files are not launched. Extensions
inherit stdin, stdout, stderr, the environment, and the working directory.
Install only extensions you trust. A missing extension is a usage error
(exit 2); one that cannot start exits 126.

`tokenfold wrap --store-originals -- cargo test` can shorten long logs while
keeping the head and tail. With storage enabled, a filter that removes styling
or lines from command text also preserves the original capture, even when the
line limit was not reached. A stored preview includes a
`tokenfold:retrieve` marker; pass its hash to `tokenfold retrieve <hash>` under
the same retrieval configuration to restore the exact captured bytes. If the
original is not opted in, is flagged by secret scanning, or cannot be stored or
retrieved under the current settings, wrap keeps the full output with mandatory
redaction. Use a private filesystem store and a retention window of at least
one day. Auto-discovered worktree retrieval settings cannot authorize wrap
storage; use an explicit `--config` for trusted project settings. Git status
bypasses truncation altogether. Explicit `--rtk` uses RTK's separate filtering
behavior for other commands. Without `--rtk-capture-raw`, Tokenfold disables RTK
recall and legacy tee archives for that invocation only, without editing RTK's
configuration.
With `--rtk-capture-raw`, Tokenfold requires `rtk config recall` to confirm file
tee mode. If RTK uses SQLite or its mode cannot be verified, filtering still
runs, but raw capture is unavailable and RTK archives remain disabled.

If captured command output is malformed JSON, `wrap` skips filters and retrieval,
keeps the bytes apart from mandatory secret redaction, and records `invalid_json`.
`tokenfold compress --format json` still exits 2 for malformed JSON.
When `--rtk` rewrites output, Tokenfold can restore the original malformed output
only if a complete raw capture is available.
Wrap also rejects a trusted filter or captured RTK rewrite that grows the bytes or
token count, or cannot be verified within the compression deadline. On RTK rollback
it uses the complete raw capture and keeps the original command exit status; it
never reruns the command. Without a complete RTK capture, there is no original
against which to verify a rewrite, and the pipeline receipt does not claim
upstream savings or a recovery marker. Tokenfold rejects ambiguous tee files
and the inline truncation notice in [RTK's file tee](https://github.com/rtk-ai/rtk/blob/develop/src/core/tee_file.rs).
The RTK stage remains external; use plain `wrap` if you need Tokenfold to
verify changes against captured command output.

Run `tokenfold stats --statusline` for one line of savings across retained
local proxy rows, not a live session or billing total. A `~` marks estimated
or unknown counts. Observe projections are not savings. Missing proxy data
and disabled analytics have distinct messages. Use `--ledger PATH` to select
a ledger; this does not enable analytics or require a running proxy.

For an optional Claude Code skill, install a Tokenfold CLI with the flag
above on your PATH. From a trusted checkout run:

```bash
claude plugin marketplace add ./
claude plugin install tokenfold@tokenfold-local
```

In a new Claude Code session, invoke `/tokenfold:savings` manually. The skill
asks Claude to run the summary command; the line enters that conversation.
For local-only viewing, use the terminal command instead. The plugin adds
no startup hook, changes no proxy settings, and does not enable analytics.

CLI analytics use a local JSONL ledger. `compress` and `wrap` check its
`[analytics].retention_days` at startup and compact at most once a day.
MCP and proxy stats accept the same `[analytics]` settings through `--config`,
`TOKENFOLD_CONFIG`, or user-global config. They do not discover worktree-local
config. A relative ledger path in a host config is resolved beside that config.
Services check retention periodically, away from request handling. When analytics
is enabled, MCP writes one best-effort row per compression call. Rejected calls
have status `error`, zero placeholders for unmeasured token counts, and no
arguments or error text. Inspection adds no row.
The proxy records one row per upstream attempt. Rows use known provider route
labels, known or pseudonymous model identifiers, and explicitly marked token
estimates where no exact count exists. Rows are written after the response is
sent. Completed responses contribute reported cache counters to
`/stats`; unreported counters are omitted rather than counted as zero.
The ledger reserves adjacent `.lock` and `.gc.tmp` paths for coordination and
staging. Don't reuse them for other files. On Unix, new and compacted ledgers
use owner-only mode bits; run the processes that share a ledger under the same account.

Use [`tokenfold gain --days 7`](docs/gain.md) for local savings, add
`--series daily --csv` for daily totals, or merge JSON snapshots offline.
[`tokenfold perf`](docs/observability.md#local-latency-percentiles) reports
measured local latency percentiles. Run [`tokenfold dashboard`](docs/observability.md#read-only-dashboard)
to find read-only dashboards for verified local proxies.

To prepare a provider-shaped body in-process, name its protocol explicitly. This
changes only eligible tool text and does not send the result:

```python
from tokenfold import prepare_request

body = {"model": "gpt-4o", "messages": [{"role": "user", "content": "hello"}]}
decision = prepare_request(body, protocol="openai_chat")
assert decision.output is body  # No eligible tool text in this example.
```

### Runnable examples (Python >=3.11, Node.js >=22, Rust >=1.98)

After building and installing the SDK, run the examples under [`examples/`](examples):

```bash
python examples/quickstart.py      # Python: prepare requests and JSON data
node examples/quickstart.mjs       # Node: prepare, preview and restore
cargo run -p tokenfold-core --example quickstart   # Rust: the embedded core API
python examples/lossy_pruning.py   # CLI: opt-in recoverable pruning, end to end
```

[`examples/quickstart.ipynb`](examples/quickstart.ipynb) is the interactive Python tour. The historical
[0.6 notebook](examples/quickstart-0.6.ipynb) retains the earlier fit and Select workflows.

## How it works

### What the model sees

```json
// Input (conceptual illustration - 2 rows shown; small inputs like this
// pass through unchanged under the never-larger guard)
[{"id":1,"role":"admin"},{"id":2,"role":"member"}]

// Tokenfold output on larger uniform arrays -> still JSON
{"__tf_cols__":["id","role"],"__tf_rows__":[[1,"admin"],[2,"member"]]}
```

Column names label each value's position in every row. Use folded JSON only
with a consumer you have validated for that representation; decode when your
application needs the original object shape. The SDK's default `Data`
representation keeps standard compact JSON.

#### Why Tokenfold Core for structured payloads?

- **Targets structured JSON, not prose.** Folds repeated keys and columns
  mechanically rather than using semantic guesswork.
- **Model-free and deterministic.** Zero models running in Core and zero GPU
  overhead.
- **Verified by exact decode.** Every lossless transform is verified by an
  in-memory round trip before emitting; lossy pruning is strictly opt-in and
  recoverable.

#### How Tokenfold decides what to fold

```mermaid
%%{init: {"theme": "base", "themeVariables": {"primaryColor": "#f8fafc", "primaryTextColor": "#0f172a", "primaryBorderColor": "#94a3b8", "lineColor": "#64748b", "edgeLabelBackground": "#f8fafc", "fontFamily": "Arial", "fontSize": "15px"}, "flowchart": {"curve": "linear", "padding": 16, "nodeSpacing": 40, "rankSpacing": 32}}}%%
flowchart LR
    accTitle: Lossless first, pruning only when opted in
    accDescr: Build a verified lossless baseline. Consider pruning only when opted in, eligible, and still needed. Store omissions before removal and use pruning only if it beats the lossless baseline; otherwise keep that baseline.
    Lossless["Build lossless JSON baseline<br/>Verify folds; retain savings"] --> OptIn{"Pruning enabled,<br/>eligible and needed?"}
    OptIn -->|No| Keep("Lossless payload<br/>+ receipt")
    OptIn -->|Yes| Prune["Rank eligible rows<br/>Store before removal"]
    Prune -->|No further savings| Keep
    Prune -->|Fewer tokens than baseline| Emit("Pruned payload<br/>+ markers and receipt")

    classDef core fill:#eff6ff,stroke:#2563eb,stroke-width:2px,color:#1e3a8a
    classDef optional fill:#f8fafc,stroke:#64748b,stroke-dasharray:5 4,color:#334155
    class Lossless,Keep core
    class Prune optional
```

<details>
<summary><strong>Text version (screen readers / no-image fallback)</strong></summary>

1. Build the lossless baseline using eligible transforms. Verify structural
   folds with an exact decode round trip and keep only token reductions.
2. Consider pruning only when explicitly opted in, the payload is eligible,
   and the lossless baseline has not already met a requested token target.
3. Rank eligible rows and store omissions locally before removing them.
   Rows refused by storage stay inline.
4. Use the pruned payload only if it has fewer tokens than the lossless
   baseline; otherwise keep the lossless baseline.
5. Emit the chosen payload and compression receipt. Pruned payloads include
   retrieval markers for stored omissions.

</details>

## Tokenfold Core

### Structural, not semantic compression

Core removes structural redundancy, not prose selected by a language model.
See [what the model sees](#what-the-model-sees) for the columnar JSON format and
the verified lossless-first pipeline. Unlike semantic prompt compressors such
as [LLMLingua](https://github.com/microsoft/LLMLingua), Core needs no model or GPU,
does not inject prompt guidance, and does not fine-tune models.

[Tokenfold Select](#tokenfold-select) complements Core when query-aware group
selection is explicitly enabled.

### Presets

| Preset | Behavior |
| --- | --- |
| `conservative` | Minification only; no restructuring of what the model sees. |
| `balanced` (default) | Minifies JSON. Eligible JSON rows fold only with `--representation folded`. Tries lossless folding on eligible logs with at least three lines. |
| `aggressive` | Also tries lossless folding on eligible two-line logs, but accepts it only if it round-trips byte for byte without increasing bytes or locally counted tokens. Higher savings caps for certain opt-in transforms: explicitly enabled `log_compaction` accepts up to 75% savings versus 65% at `balanced`, and still requires lossy fidelity and consent. |

Provider message formats (`openai_json`, `anthropic_json`) use minification
only; explicit column folding applies to generic JSON (`--format json`). By
default, the proxy compresses eligible tool results on supported Chat Completions,
Anthropic Messages, and OpenAI Responses routes without minifying the provider
envelope. The previous Chat and Messages envelope minifier is opt-in with
`--cache-mode token --envelope-minify`;
see [observation compression](docs/configuration.md#provider-observation-routes).

> [!NOTE]
> `schema_compaction` is not enabled by any preset. Unlike the default
> transforms, it truncates `examples` arrays and is not reversible.

## Measured results

### SDK downstream-answer diagnostic

On 2026-11-10, one free hosted model (`nvidia/nemotron-3.5-super-vl:free`,
Nvidia provider) answered 12 predeclared tasks twice per arm, with counterbalanced
order and exact typed-JSON grading. The 48 completed quality calls measured
answers, not just whether answer text survived compression. The table also
includes the November 30 follow-up on the same four JSON tasks:

| Path | Distinct tasks x trials | Baseline correct | Candidate correct | Provider prompt tokens |
| --- | ---: | ---: | ---: | ---: |
| Column-only folded JSON (values inline) vs. compact JSON | 4 x 2 | 8/8 | **8/8** | 24,496 -> 17,784 (**27.4% fewer**) |
| Original folded JSON vs. compact JSON | 4 x 2 | 8/8 | **6/8** | 24,496 -> 16,600 (**32.2% fewer**) |
| Select at a 50% rendered-text budget vs. full context | 8 x 2 | 16/16 | 16/16 | 5,706 -> 3,416 (**40.1% fewer**) |

**Exact recovery did not guarantee correct model answers:** both folded-JSON
failures misread the same nested API record's plan tier and seat count. Default
SDK `Data` uses compact JSON; folding requires explicit opt-in. Select matched
its baseline on these eight synthetic tasks, not a representative accuracy test.
Repeated trials are not additional independent tasks; Select remains unqualified.

The [column-only follow-up](https://github.com/snchimata/tokenfold/blob/b36522c7f09b558313072fa112af353c7aabe437/docs/sdk-benchmarks-0.6.0.md#column-only-folding-follow-up-2026-11-30)
reran the same four exposed JSON tasks twice on the same hosted model. Keeping
values inline avoided both lookup errors; the original fold again scored 6/8.
See the [saved replies and token counts](https://github.com/snchimata/tokenfold/blob/b36522c7f09b558313072fa112af353c7aabe437/eval/research/sdk_quality_columns_only_followup.json).
This was not a new SDK default or a general accuracy result.

The first model scope stopped on a rate-limited probe, with all 48 quality cells
unexecuted; it is retained, not scored as 0% accuracy or silently retried.
See the [full method, failures and limits](docs/sdk-benchmarks-0.6.0.md),
[frozen prompts and oracles](eval/research/sdk_quality_corpus.json), and
[all-attempt results](eval/research/sdk_quality_results.json).

### Lossless corpus counts

Historical 0.6 `o200k_base` counts, original input versus lossless output
across the six-fixture Headroom corpus. This used the old folding default,
not the native 0.7 JSON default:

<div align="center">
  <img src="https://raw.githubusercontent.com/snchimata/tokenfold/main/docs/assets/Chart.png" alt="Exact tokens: original input vs. Tokenfold lossless output across the six-fixture Headroom corpus" width="80%" />
</div>

<div align="center"><sub>Original input vs. Tokenfold lossless output, exact o200k_base token counts</sub></div>

### Competitive comparison

The following tables record the saved 0.6 experiments, not results for the
0.7 default or for its explicit column-only representation.

#### Tokenfold Core vs. Headroom (all 6 fixtures)

| Workload | Original | Tokenfold | Headroom | Token winner; recovery |
| --- | ---: | ---: | ---: | --- |
| Flat uniform records | 826 | **366** | 826 | **Tokenfold (-55.7%); both exact** |
| Nested API response | 3,812 | **1,376** | 3,812 | **Tokenfold (-63.9%); both exact** |
| Semi-uniform incident feed | 7,216 | **6,144** | 6,963 | **Tokenfold (-14.9%); Headroom altered payload** |
| Deeply nested OpenAI payload | 346 | **229** | 335 | **Tokenfold (-33.8%); Headroom altered payload** |
| Nested compression report | 195 | **128** | 195 | **Tokenfold (-34.4%); both exact** |
| Deeply nested report schema | 676 | **472** | 676 | **Tokenfold (-30.2%); both exact** |
| Six-fixture corpus | 13,071 | **8,715 (33.3% saved)** | 12,807 (2.0%) | **Tokenfold won 6/6; exact recovery 6/6** |

*See the [Headroom methodology](#head-to-head-with-headroom) for environment setup, pinned comparator revision, and reproduction.*

#### Tokenfold JSON vs. TOON (all 7 fixtures)

| Workload | Compact JSON | Tokenfold JSON | TOON 4.1.1 | Token winner; round trip |
| --- | ---: | ---: | ---: | --- |
| Flat uniform records | 586 | **366** | 377 | **Tokenfold (-37.5%); both round trip** |
| Nested API response | 2,366 | **1,376** | 2,839 | **Tokenfold (-41.8%); both round trip** |
| Semi-uniform incident feed | 6,144 | **6,144** | 6,579 | **Tokenfold retains compact JSON; both round trip** |
| Deeply nested OpenAI payload | 229 | **229** | 237 | **Tokenfold retains compact JSON; both round trip** |
| Nested compression report | 128 | **128** | 131 | **Tokenfold retains compact JSON; both round trip** |
| Deeply nested report schema | 472 | **472** | 517 | **Tokenfold retains compact JSON; both round trip** |
| Wide metrics table | 6,310 | **4,061** | 4,161 | **Tokenfold (-35.6%); both round trip** |
| **Seven-fixture corpus** | **16,235** | **12,776** | **14,841** | **Tokenfold fewer on 7/7 (3 transforms, 4 never-larger guards); 13.9% fewer than TOON** |

In aggregate across the seven fixtures:

| Encoding across seven JSON fixtures | Exact tokens | vs. compact JSON |
| --- | ---: | ---: |
| **Tokenfold JSON** | **12,776** | **21.3% fewer** |
| Compact JSON | 16,235 | baseline |
| Official TOON CLI 4.1.1 | 14,841 | 8.6% fewer |

On irregular structures, TOON can use more tokens than compact JSON. Tokenfold's
never-larger guard retains compact JSON when an eligible lossless transform
would not reduce the exact token count.

All counts use exact `o200k_base` recounts. Tokenfold passed exact recovery on
all six Headroom fixtures and all seven TOON fixtures; Headroom's emitted JSON
matched the input value on 4/6 fixtures (the semi-uniform incident feed and the
deeply nested OpenAI payload differed), so its aggregate reduction is not a
lossless result. See the [Headroom methodology](#head-to-head-with-headroom)
and [TOON methodology](#tokenfold-vs-toon) for the versioned corpora, pinned
comparator revisions, and full fixture-level results.

<a id="head-to-head-with-headroom"></a>

<details>
<summary><strong>Headroom benchmark methodology and reproduction</strong></summary>

This historical comparison covers the 0.6 default local generic-JSON paths,
not multi-turn message history or hosted proxy behavior. On these raw JSON
arrays, schemas, and nested payloads, the 0.6 Tokenfold path produced fewer tokens than
[Headroom](https://github.com/headroomlabs-ai/headroom) on **all six** while
decoding every value exactly.

Both outputs were recounted with exact `o200k_base`. Tokenfold passed exact
decode checks on 6/6 fixtures; Headroom's emitted JSON matched the input value
on 4/6, so its aggregate reduction is not a lossless result. This comparison
uses each project's default local generic-JSON API, not hosted proxy behavior,
with Headroom pinned to [`4c9c29c`](https://github.com/headroomlabs-ai/headroom/commit/4c9c29c421224920dee682a0cb0c688c1c71e64e).
See the [checked-in report](eval/research/provider_results.json),
[corpus](eval/research/provider_corpus/manifest.json), and
[reproduction command](eval/research/README.md).

</details>

<a id="tokenfold-vs-toon"></a>

<details>
<summary><strong>TOON benchmark methodology and reproduction</strong></summary>

Tokenfold now supports TOON as an explicit, round-trip-verified output codec.
Its default structural JSON encoding is still the better choice when the goal
is the fewest tokens.

The new `examples/toon_metrics.json` fixture is a 120-row, wide, uniform
metrics table - the shape where TOON is expected to be strongest. Tokenfold
produced fewer tokens than TOON on all seven fixtures and used **13.9% fewer
tokens in aggregate**: a reducing structural transform on three fixtures, and
the never-larger guard retaining compact JSON (still smaller than the TOON
output) on four. Both paths passed lossless recovery checks.
The benchmark uses exact `o200k_base` counts and the same versioned corpus for
both tools. See the [checked-in TOON report](eval/research/toon_results.json)
and [reproduction command](eval/research/README.md).

</details>

<br />

### Tokenfold Select v3 benchmarks

Saved results from the [published v3 benchmark snapshot](https://huggingface.co/snchimata/tokenfold-select-v3/blob/317d3424d3de78c1a708c42a47a7812ab877f1a8/README.md),
pinned to model-card revision `317d3424d3de78c1a708c42a47a7812ab877f1a8`.
These measurements include the scorer **and whole-group allocator**, not the
scoring model alone. Core's lossless benchmarks are separate above.

#### Context-token reduction at a 50% budget

Select v3 removed **50.0-60.0%** of the original context tokens in these five
saved development examples. Both models had the same exact `o200k_base` output
cap for each workload; retained V3 groups were copied without rewriting.

| Workload | Original tokens | Select v3 output | V3 reduction | Kompress v2 output |
| --- | ---: | ---: | ---: | ---: |
| Code | 4,411 | 2,205 | **50.0%** | 2,149 |
| JSON | 1,303 | 651 | **50.0%** | Refused; 1,303 raw |
| Logs | 1,103 | 503 | **54.4%** | Refused; 1,103 raw |
| Multi-turn | 587 | 235 | **60.0%** | 284 |
| Retrieval | 4,498 | 2,217 | **50.7%** | 2,219 |

One exposed source per workload; JSON and logs share a source population.
Token reduction does not establish answer accuracy or semantic preservation.
Six of ten historical Kompress cells refused the budget across the 25%/50%
screen; refusals and raw fallbacks are **inconclusive, not V3 wins**. The
[full ten-cell history](https://huggingface.co/snchimata/tokenfold-select-v3/blob/317d3424d3de78c1a708c42a47a7812ab877f1a8/README.md#benchmark-methodology)
retains every result.

#### Resident-warm complete-request latency at a 50% budget

| Workload | Select v3 ms | Kompress v2 ms | V3 time difference |
| --- | ---: | ---: | ---: |
| Code | 146.088 | 200.304 | -27.1% |
| Retrieval | 139.291 | 201.564 | -30.9% |
| Multi-turn | 66.572 | 77.751 | -14.4% |

Resident-warm RTX 5080 research pipelines, FP32 parameters/BF16 compute;
startup excluded. Code and retrieval each use one historical request per model;
multi-turn uses the median of five. Separate time blocks, not controlled-idle or paired trials.
These are descriptive development observations, **not representative quality, population p50/p95, or superiority qualification**.

<details>
<summary><strong>Benchmark methodology and preserved history</strong></summary>

RTX 5080, FP32 parameters/BF16 compute, cache off, TF32 off, one Torch thread.
V3 used the serialized SDPA research runner; Kompress v2 used native EAGER.
Complete-request clocks include grouping, counting, IPC, scoring, allocation,
final recount and applicable teardown, but **exclude process/model startup and
conditioning**. They are not cold-CLI or quickstart-SDK latency measurements.

The models ran in separate time blocks. The five-request multi-turn repeat was
not controlled-idle: the GPU-busy admission gate was explicitly waived, with
pre-model busy observations of 25% and 38%. All five samples per model are
retained. The earlier multi-turn result was **69.362 ms vs 64.411 ms** (V3 time
7.7% higher), and remains in the history rather than being replaced by the
repeat's sample medians.

The shared synthetic publisher-data pilot has incomplete comparator/answer
evaluation; its literal-substring checks are not answer accuracy. The separate
[partial answer-lookup evaluation](https://huggingface.co/snchimata/tokenfold-select-v3/blob/317d3424d3de78c1a708c42a47a7812ab877f1a8/QUALITY-EVAL.json)
also remains incomplete, with no overall quality score or qualified 90%
comparability claim.

Sources: [exact counts, timings, all repeat samples and refusals](https://huggingface.co/snchimata/tokenfold-select-v3/blob/317d3424d3de78c1a708c42a47a7812ab877f1a8/COMPARISON.json),
[validation](https://huggingface.co/snchimata/tokenfold-select-v3/blob/317d3424d3de78c1a708c42a47a7812ab877f1a8/VALIDATION.json), and
[full methodology](https://huggingface.co/snchimata/tokenfold-select-v3/blob/317d3424d3de78c1a708c42a47a7812ab877f1a8/README.md#benchmark-methodology).
</details>

<details>
<summary><strong>Historical Select v1 benchmarks (not v3 results)</strong></summary>

The original [Tokenfold Select v1][tokenfold-select-v1] model card reports the
following literal-answer-retention results against Kompress-v2 and BM25.
These are source-reported external results, not Core CI or v3 results.

| Tokens kept | Tokenfold Select | Kompress-v2 (Headroom) native | Kompress-v2 (Headroom) relevance | BM25 | vs. best baseline |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 50% | **86.3%** | 66.5% | 80.5% | 79.4% | **+5.8 pp** |
| 25% | **70.3%** | 47.2% | 61.5% | 60.7% | **+8.8 pp** |
| 10% | **39.9%** | 30.4% | 37.7% | 37.7% | **+2.2 pp** |

In this v1 evaluation, Select beat every measured baseline at every budget.
At a 25% budget, the fine-tuned ranker keeps the answer **70.3% of the time**:
an **8.8 percentage-point** lead over the strongest baseline (Kompress-v2 relevance, 61.5%), and a
**15.8% relative lift** over BM25 (60.7% -> 70.3%). Critical-content survival is
**100% at every measured budget** through allocator force-keep. Results are
three-seed repeated subsampling over roughly 73,000 training and 24,000
held-out fixtures per run; the [v1 model card][tokenfold-select-v1] publishes the
training recipe and full baseline set. Here, task success means the literal
gold answer survived selection under the stated budget.
These are source-reported external results, pinned by model revision in the
[metric manifest](tests/fixtures/readme_metrics.json); Core CI does not reproduce them.

See the [Select v1 model card][tokenfold-select-v1] for its setup, evaluation,
training data, and limitations.

</details>

<br />

## Extended tooling

### Reversible HTML, tables, configuration, logs and diffs

Use a private local store to keep omitted bytes. Standard builds include
HTML extraction, but it runs only when explicitly requested. It keeps text
from a main or article element without fetching resources or rendering the page.

```sh
tokenfold compress page.html --format text --enable html_extract \
  --compressors html_extract --fidelity reversible --keep-ratio 0.3 \
  --retrieval-store ./private-store --output page.frame
tokenfold retrieve - --retrieval-store ./private-store < page.frame > restored.html
```

Use both flags with the same ID: `table_select` for tables, `config_compact`
for configuration, `log_select` for build logs, or `diff_select` with
`--format diff` for unified diffs. These are not lossless inline formats.
Only use `retrieve -` on a `$tf_text_v1` frame; if compression passes the
source through, keep that output as-is. Recovery requires the same authorized
namespace and all unexpired originals. A missing reference or restore limit
violation fails without partial output. The frame and restored text must
each fit in 8 MiB. A smaller configured restore limit still applies.

### Local worksheet and document tools

Standard builds include offline document inspection. Pass a provider request on stdin:

```sh
tokenfold inspect-documents < request.json
tokenfold inspect-documents --pages 5 --pages 2 --tokens-per-page 800 < request.json
```

The second example assumes two documents. Supply one page count per
document in request order and your own estimated tokens per page, or omit
both options to get counts only. The report counts document parts in
Chat, Responses, Messages and Gemini JSON without fetching, decoding,
rewriting or printing file contents. PDF classification uses declared
metadata or filename, not file inspection. A file ID alone counts as a
document, not a confirmed PDF. Estimates are not provider usage.

To export a worksheet, build with `cargo build --locked -p tokenfold-cli --features docs`. This also
runs offline. Use a trusted workbook and private output paths:

```sh
target/debug/tokenfold sheet-csv --experimental --sheet Records report.xlsx > rows.csv
target/debug/tokenfold compress rows.csv --format text --enable table_fold \
  --compressors table_fold --fidelity lossless > rows.folded
target/debug/tokenfold decode rows.folded > restored.csv
```

Keep the original XLSX. The first command exports raw cell values from one
visible sheet, **not** workbook formatting, charts or other sheets. Dates
can appear as serial numbers. It does not recalculate formulas. Unsupported
workbooks, including macros, external links and formulas in the selected
sheet, are refused. The input limit is 16 MiB. The lossless folding step
can restore the CSV byte for byte, not the XLSX.

### Experimental image preparation

Standard builds support OpenAI Chat and Responses image detail reduction.
This is an explicit local preparation step, not a proxy default. It makes no
provider calls. Use a private directory for the request and output:

```sh
tokenfold prepare-images --provider openai \
  --experimental --store-originals < request.json > prepared.json
```

Only direct image parts in the final explicit user turn are eligible.
`openai` sets Chat or Responses image detail to low without fetching or
decoding images (omit `--max-edge`). For `anthropic` and `gemini`, build with
`cargo build --locked -p tokenfold-cli --features image-resize`. This enables
local resizing of inline base64 PNG/JPEG images only when the encoding
shrinks. `--max-edge` defaults to 1024 pixels. Input is limited to 16 MiB of JSON, eight candidate
images and 4096 pixels per decoded axis. Animated PNG, non-default orientation,
ambiguous keys, excessive complexity and JSON spellings that cannot round-trip
except for whitespace are refused. Use lossless input for fine text or diagrams.

The result contains `request` and `receipt`. Send only the request to a
provider. The receipt hashes the original bytes and the compact prepared
request (SHA-256), not the outer envelope. Changes are lossy and require
**storing the entire original request**, not just the images, in the trusted
local filesystem retrieval store. Before expiry, recover it with
`tokenfold retrieve HASH --retrieval-namespace NAME` using the receipt's
`original_sha256` and `namespace`. No change means no storage. Secret
screening is not OCR: don't submit sensitive images or credentials.


These additional capabilities extend Core with recoverable pruning and an
explicit TOON output codec.

| Capability | What you get |
| --- | --- |
| **Recoverable pruning** | Drop low-signal JSON rows only after storing them locally; fetch any omission with `tokenfold retrieve` |
| **JSON or TOON output** | Keep Tokenfold's compact JSON default or explicitly emit verified TOON for compatible consumers |

### Recoverable lossy pruning

**Pilot only.** Recoverable does not mean answer-preserving. In the
[executable pruning pilot](eval/pruning_protocol.md), a consumer summed the
visible credits as 103 cents instead of 234. Retrieve missing rows before
computing totals or making claims about the whole result set.

Native 0.7 compression keeps JSON readable by default, and column folding is
opt-in. Large heterogeneous JSON arrays can also use recoverable pruning when
strict context budgets apply:

| | Lossless - default | Recoverable lossy - opt-in |
| --- | --- | --- |
| **What it does** | Minifies JSON; explicit `--representation folded` folds repeated keys into columns but keeps values inline | Adds deterministic ranking and retrieval markers for selected array rows |
| **Best on** | Uniform records, schemas, logs, diffs | Search results, mixed event feeds, agent traces, long arrays |
| **Measured here** | **37.9%** fewer local tokens on the 30-record API response with the native 0.7 default | **50.4-96.3%** fewer tokens in the pruning examples (40-event feed at 50.4-65.5%; 100-row showcase at 96.3%) |
| **Recovery** | All data remains in the payload | Every emitted marker resolves through the local retrieval store |


Lossless folding has a ceiling on heterogeneous arrays. `--fidelity reversible`
(also spelled `--prune`) ranks rows,
keeps the strongest signals, and replaces selected rows with compact
`{"$tf_ref": {...}}` handles. A row leaves the payload only after the local
store accepts it.

```bash
tokenfold compress examples/incident_feed.json --format json \
  --fidelity reversible --keep-ratio 0.35 --output feed.compact.json
```

To remove rows without keeping recoverable evidence, the local CLI requires
both `--fidelity lossy` and `--allow-unrecoverable`. See
[compression fidelity](docs/configuration.md#compression-fidelity).

With the current pruning policy on the bundled 40-event feed:

| Mode | Exact tokens | Reduction | Events kept | Incident kept |
| --- | ---: | ---: | ---: | :---: |
| Lossless | 6,144 | 14.9% | 40 | Yes |
| `--keep-ratio 0.35` | 3,576 | **50.4%** | 14 | Yes |
| `--keep-ratio 0.05` | 2,486 | **65.5%** | 3 | Yes |

The planted `503` with `success: false` and `retries: 7` survived every shown
setting. Current pruning keeps recognized error rows inline even when there is
no budget for optional rows. Among optional rows with equal query relevance,
the first row of a sustained numeric shift ranks ahead of isolated outliers.
Long rows
amortize marker overhead further: the 100-result showcase reaches **96.3% fewer tokens**
(`--keep-ratio 0.02`, `examples/max_showcase.json`; see
[`tests/fixtures/readme_metrics.json`](tests/fixtures/readme_metrics.json)).

Fetch a dropped row using the same `--retrieval-store` and
`--retrieval-namespace` as the compression run:

```bash
tokenfold compress examples/incident_feed.json --format json \
  --prune --keep-ratio 0.35 --output feed.compact.json \
  --retrieval-store ./store --retrieval-namespace incident-demo
tokenfold retrieve cb13cc59cca0c218c579cd1d4b3cbab58d6dea265eb995cc9c00faf0cd0a6856 \
  --retrieval-store ./store --retrieval-namespace incident-demo
# {"seq":1,"ts":"2026-08-15T00:01:11Z","subsystem":"index-writer",...}
```



What the flags mean:

- `--keep-ratio` is an aggression hint over eligible array items. Lower keeps
  fewer rows; it is not a whole-document guarantee.
- `--target-tokens` is the whole-document goal. Tokenfold stops when it reaches
  the target losslessly and reports `best_effort` when the safe transform set
  cannot reach it (`unreachable` when protected content alone exceeds the target).
- `--preserve <path>` protects a named array; nested paths conservatively
  protect their nearest eligible ancestor.
- With `--fidelity reversible`, generic JSON can offload eligible opaque string
  values of at least 4 KiB. Tokenfold counts the complete result and keeps the
  string inline if evidence cannot be stored. A failed `--require-target` does
  not publish the offloaded strings.
- Generic JSON only: lossy pruning does not run on OpenAI or Anthropic message
  payloads. Pass the same `--retrieval-store`/`--retrieval-namespace` to
  `tokenfold retrieve` that the compress run used.
- Storage is fail-closed: refused rows stay inline, and detected secret-shaped
  bytes are never persisted. Lossy pruning requires the `filesystem` retrieval
  backend with TTL >= 24h (memory backends and near-immediate expiry are
  rejected); `$tf_ref` is reserved.

For plain `path:line:excerpt` search output, `--enable search_fold` can fold
repeated paths without dropping any result. `tokenfold decode --from text`
restores the original search output. Mixed or ambiguous lines stay inline.

Preview the projected savings with no store writes:

```bash
tokenfold inspect examples/incident_feed.json --format json \
  --prune --keep-ratio 0.35
```

The Python SDK can stage recoverable pruning using an explicitly enabled store.
This example uses a temporary directory and restores the complete decoded value:

```python
import json
from tempfile import TemporaryDirectory
from tokenfold import Tokenfold

feed = {"events": [{"id": i, "detail": "fixture event " * 32} for i in range(20)]}
with TemporaryDirectory() as store, Tokenfold(store=True, data_dir=store) as client:
    decision = client.prepare(feed, fidelity="reversible", policy={"keep_ratio": 0.35})
    assert json.loads(client.restore(decision.output)) == feed
```

<details>
<summary><strong>Current Phase 1 constraints</strong></summary>

Treat `$tf_ref` as reserved and do not enable lossy pruning on documents that
already contain retrieval markers. Filesystem entries are published under a
cross-process lock, and a refused batch leaves every candidate inline.

Preview is a projection rather than a filesystem transaction, so a real run may
keep more rows if storage becomes unavailable.

</details>


### Optional TOON output codec

Compact Tokenfold JSON remains the default. For a TOON-aware consumer, request
TOON explicitly and decode it through the same verified codec:

```bash
tokenfold compress examples/toon_metrics.json --format json \
  --preset conservative --encoding toon --output payload.toon
tokenfold decode payload.toon --from toon --output payload.json
```

TOON is available only for generic JSON without pruning and never activates
implicitly. Tokenfold refuses encodings that would change JSON literals or
exceed the original input's byte size or local token count. A refused encode
does not emit JSON instead or store the original. When TOON meets the input
limits but costs more tokens than the intermediate compact JSON, the receipt
still reports that difference.


<br />

## Safety and auditability

See [security and offline use](docs/security-model.md), [platform support](docs/platform-support.md),
[limitations](docs/limitations.md), and [troubleshooting](docs/troubleshooting.md).

- **Never larger:** Core keeps a transform only when exact recounting shows a
  reduction; a lossy branch must also beat the lossless result.
- **Reversible structure:** JSON folds must pass an exact round trip.
- **Protected content:** provider system messages and latest-user content are
  held behind format-aware safety gates.
- **Clear provenance:** exact tokenizer counts, heuristics, and extrapolations
  are labeled separately.
- **Actionable receipts:** every result lists savings, transforms, warnings,
  retrieval state, and final status.
- **Local control:** detected secrets are redacted before reports or storage;
  policy learning changes configuration only with `--apply`.

Exact decode proves data recovery, not unchanged downstream task accuracy.
Validate folded payloads with your representative workload.

The offline fidelity gate uses deterministic lexical-overlap, critical-token,
and containment proxies. Those checks catch regressions but do not establish
semantic equivalence or downstream task success. Runtime `quality` fields are
absent unless a versioned evaluator has supplied data; applications should run
their own representative task evaluation before enabling lossy pruning.

<br />

## Reproduce the results

```bash
# 96.3% maximum-compression showcase, mixed-feed curve, retrieval, and preserve
python examples/lossy_pruning.py

# Bounded seeded smoke (on Windows: python benchmarks/run --seed 42)
benchmarks/run --seed 42

# Full transform regression benchmarks, including the detector
cargo bench -p tokenfold-core

# Head-to-head provider benchmark (setup and pinned dependency command)
# See eval/research/README.md

# Small exact-token CLI example
cargo run --release --locked -p tokenfold-cli -- \
  inspect examples/api_response.json --format json
```

The bundled 30-record API response reports 3,812 -> 2,366 local tokens with
the native 0.7 default, a **37.9% lossless reduction**. The saved 0.6 folding
experiment reported 3,812 -> 1,376; it is not the current default.
Benchmark sources and thresholds live in [CHANGELOG.md](https://github.com/snchimata/tokenfold/blob/main/CHANGELOG.md)
and [`crates/tokenfold-core/benches/THRESHOLDS.toml`](https://github.com/snchimata/tokenfold/blob/main/crates/tokenfold-core/benches/THRESHOLDS.toml).

Run `cargo bench --locked -p tokenfold-core --bench compression_bench -- --transforms`
to reproduce the CI latency check for the core mode matrix and mandatory
redaction. Each fixture gets three warmups and 21 timed calls, including the
pipeline and tokenizer, excluding input construction and reference checks.
Every measured call must apply the named transform, change the bytes and
match independent counts from the bundled reference encoding. Only redaction
may succeed without reducing tokens. The per-case p95 ceilings in
`THRESHOLDS.toml` are regression limits for these small synthetic inputs,
not service latency guarantees or fidelity qualification. Reversible planners
and the 2 MB JSON gate have separate measurements.

The seeded smoke uses one Cargo job and runs offline after dependency setup
(`cargo fetch --locked`). Its JSON report includes input hashes, exact local
token counts (bundled `o200k_base`, no local model overrides), compression
savings, and p50/p95 latency. It measures memory
separately: total allocator requests and peak additional live requested bytes
above the pre-call baseline, **not** process RSS. The seed controls the inputs,
not the timing or allocation results. The smoke checks exact accounting and
the JSON savings floor; it does not qualify the 2 MB performance target.
Run `python benchmarks/check_seeded.py` to verify same-seed replay and the
report contract against real runs.

<br />

## Contributing

Issues and pull requests are welcome. Run the relevant checks before opening a
PR:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
python eval/run_fidelity.py --gate --profile smoke-first-consumer
python eval/test_baseline_fixture_contract.py
python eval/audit_quality_sample.py --check
cd packages/tokenfold && npm ci && npm test
```

<br />

## License

[Apache-2.0](https://github.com/snchimata/tokenfold/blob/main/LICENSE)

---

<div align="center">

### Start folding today

Start with one representative payload, inspect the receipt, and see how many
tokens your application can stop sending today.

<br />

If Tokenfold earns a place in your stack, a star on
[GitHub](https://github.com/snchimata/tokenfold) helps the next team find it.

<br />

<a href="https://github.com/snchimata/tokenfold"><img src="https://img.shields.io/github/stars/snchimata/tokenfold?style=social" alt="Star Tokenfold on GitHub" /></a>



<img src="docs/assets/tokenfold-logo.png" alt="Tokenfold logo" width="120" />

</div>

[tokenfold-select]: https://huggingface.co/snchimata/tokenfold-select-v3
[tokenfold-select-v1]: https://huggingface.co/snchimata/tokenfold-select
