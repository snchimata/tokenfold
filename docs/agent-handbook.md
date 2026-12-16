# Agent, proxy and CLI handbook

[Back to Tokenfold](../README.md) | [Agent setup](#coding-agents-and-mcp-integration) | [Proxy](#proxy-routing-and-measurement) | [CLI](#cli-and-low-level-python)

### Coding agents and MCP integration

Coding agents can exhaust context limits on large shell outputs. Tokenfold runs as a
stdio MCP server exposing `tokenfold_compress`, `tokenfold_inspect`,
`tokenfold_detect`, `tokenfold_retrieve`, and `tokenfold_stats`, with pre-configured filters for Git
status, diffs, build output, and test logs before they consume agent context.
For clients that support custom headers, the proxy also offers
[opt-in Streamable HTTP on loopback](configuration.md#mcp-over-loopback-http).
In a trusted project, run `tokenfold init --detect` to list likely hosts
without starting them. For [project MCP configuration](configuration.md#project-mcp-hosts)
in Cursor, Gemini CLI, Kilo, OpenCode, Qwen Code, Roo Code, VS Code or Zed,
preview first: `tokenfold init --agent cursor --mcp --dry-run`.

For Claude Code or Codex:
[Codex installation options](configuration.md#durable-codex-configuration)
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
(Claude Code) or add `--agent codex`. See [companion installation](configuration.md#serena-companion)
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
[`docs/configuration.md`](configuration.md) for tested MCP JSON/TOML and every environment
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

For Claude Code 2.1.337 on [Microsoft Foundry or Vertex AI](deployment.md#claude-code-cloud-routes),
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
default to `gpt-4o-mini`. See [routing and retrieval](configuration.md#single-prompt-agent-routing)
before selecting a custom upstream. Named local checks are not live
qualification; Factory authentication remains unverified.

For **GitHub Copilot CLI 1.0.110**, use a trusted project and an OpenAI
provider key in `COPILOT_PROVIDER_API_KEY`, not a GitHub subscription token.
Preview with `tokenfold launch copilot --dry-run`. This is a
[passthrough-only BYOK route](configuration.md#copilot-cli-byok):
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

## Proxy routing and measurement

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

[Explicit CLI updates](platform-support.md#explicit-cli-updates):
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
use an authenticated TLS gateway and [network isolation](deployment.md#native-service);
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
destination. See [trusted upstream routing](configuration.md#trusted-upstream-routing).
HTTPS checks certificates and hostnames against bundled Mozilla and system
roots. Use a host-managed `--ca-bundle` to add a private CA without turning off
verification. See [upstream TLS trust](configuration.md#upstream-tls-trust).
`--observe` measures potential savings while sending the original body unchanged,
including any secrets it already contains. See [observe mode](configuration.md#observe-mode).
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
ends the stream without changing the status. See [phase limits](configuration.md#upstream-timeouts).

The proxy returns the upstream status, body,
and `Retry-After` header without following redirects or retrying by default.
See [opt-in upstream retries](configuration.md#upstream-retries). It buffers ordinary responses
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

### Proxy request and response

This example shows a request with an eligible tool result on the default route.
Check `usage_disposition` before interpreting a missing token count.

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
See the [SDK simulation guide](sdk-migration.md#simulate-without-sending-or-storing-a-payload)
for provider formats and report fields.

`tokenfold output-savings --from-log holdout.jsonl` compares externally
recorded conversation-level output-token totals. See the
[offline holdout format and evidence requirements](output-savings.md).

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

Use [`tokenfold gain --days 7`](gain.md) for local savings, add
`--series daily --csv` for daily totals, or merge JSON snapshots offline.
[`tokenfold perf`](observability.md#local-latency-percentiles) reports
measured local latency percentiles. Run [`tokenfold dashboard`](observability.md#read-only-dashboard)
to find read-only dashboards for verified local proxies.

## Application integrations

| You use | Where to put Tokenfold |
| --- | --- |
| Python or TypeScript / Node.js | [Prepare a request locally](../docs/sdk-migration.md), inspect the decision, then send it with your own client. |
| Rust | [Embed the engine](../examples/quickstart.rs) instead of running a separate proxy. |
| OpenAI-compatible Chat, OpenAI Responses or Anthropic Messages | [Forward through the proxy](../docs/configuration.md#provider-observation-routes) to compact eligible tool results while leaving the surrounding request structure intact. |
| Gemini | [Prepare explicit requests](../docs/sdk-migration.md#prepare-explicit-gemini-requests) in Python or Node. Send prepared raw JSON as bytes to keep whitespace savings. |
| Amazon Bedrock Converse | Prepare arguments in Python **before** the provider SDK signs the request. |
| LangChain | Prepare tool messages or history, report receipt metrics, or explicitly select documents with BM25. |
| LangGraph or CrewAI | Pass a reference instead of copying a large payload between [graph nodes](../examples/handoff_langgraph.py) or [tools](../examples/handoff_crewai.py). |
| Strands | Choose a tool-result hook or a model wrapper. The wrapper prepares outbound history without changing stored messages. |
| CrewAI, AutoGen Core or Agno | Prepare eligible tool results in CrewAI and AutoGen, or prepare at Agno's model invocation boundary. |
| LiteLLM or ASGI | Use a [LiteLLM callback](../docs/integrations/litellm.md) for completed tool turns or [ASGI middleware](../docs/asgi.md) for selected unsigned JSON bodies. |
| Another language or agent | Call [local HTTP compression](../docs/configuration.md#local-compression-sessions) yourself or expose [MCP tools](../README.md#coding-agents-and-mcp-integration) for the agent to invoke. |

[Browse the opt-in Python adapters](../crates/tokenfold-py/python/tokenfold/integrations) &middot; [Choose an integration](../docs/integrations.md)

### Deployment options

- **Workstation:** [verify native downloads](../docs/agent-handbook.md#proxy-routing-and-measurement) against `SHA256SUMS`. Keep the CLI and proxy on matching versions.
- **Background proxy:** follow the [service guide](../docs/service.md) for Linux, Windows Task Scheduler or macOS LaunchAgents. Claude service profiles are Linux-only.
- **Container:** follow the [container guide](../docs/container.md). Keep the dashboard and control routes private.
