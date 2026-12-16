# Python provider wrapper compatibility

This manual check tests one candidate technique for the 0.7 Python wrapper.
It uses pinned real SDK classes and an in-memory HTTP transport: no provider
account, real credential, native addon, or running service is needed.

Inside a disposable virtual environment, from the repository root:

```sh
python -m pip install --only-binary=:all: -r tests/spikes/python-provider-wrap.requirements.txt
python -B -W error::RuntimeWarning -m unittest discover -s tests/spikes -p python_provider_wrap_check.py -v
```

The probe qualifies copy-and-patch for these pins, not a shipped wrapper. The
preparation callback is a test stand-in; it does not qualify the Rust skeleton,
inline cap, or latency. Only OpenAI, Azure OpenAI, and base Anthropic client
classes are exercised, not Anthropic cloud variants or framework entry points.

The key distinction is that decorated async resource methods may look
synchronous until unwrapped for inspection. Anthropic's `messages.stream()`,
in contrast, is a synchronous factory even on the async client. Patch it
separately and return the provider's manager without awaiting or wrapping it.

## LangChain routing

Run this separate probe in the same disposable environment:

```sh
python -m pip install --only-binary=:all: -r tests/spikes/python-langchain-wrap.requirements.txt
python -B -W error::RuntimeWarning -m unittest discover -s tests/spikes -p python_langchain_wrap_check.py -v
```

| Pinned framework path | Observed SDK call | Reaches the copy-and-patch hook? |
| --- | --- | --- |
| ChatOpenAI ordinary Chat / Responses | `chat.completions.with_raw_response.create` / `responses.with_raw_response.create` | Yes |
| ChatOpenAI structured Pydantic result | `with_raw_response.parse` on Chat or Responses | No; original tool bytes go out unchanged |
| ChatAnthropic stream / async stream | `messages.with_raw_response.create(stream=True)`, not the provider's `messages.stream` factory | Yes |
| ChatAnthropic with explicit betas | `beta.messages.with_raw_response.create` | No; original tool bytes go out unchanged |

Use these results to choose where the framework adapter prepares tool messages.
Do not promise that wrapping a base SDK client covers its structured or beta
helpers. The mock exercises routing, not native preparation, provider behavior,
or the Beta 3 lowest/latest dependency matrix.

## Native Claude compaction (P56)

Run against the version pinned in
[the recorded fixture](../fixtures/agent-replay/claude-compaction.json), from
the repository root. Use absolute executable paths and keep the built
Tokenfold CLI and proxy binaries together:

```sh
python -B tests/spikes/claude_compaction_loopback.py --claude /path/to/claude --tokenfold /path/to/tokenfold
```

The probe uses disposable homes, a deterministic local MCP tool, and a synthetic
loopback provider. It compares direct Claude Code with `tokenfold launch claude`
and a provider-only proxy. Both proxy runs must forward smaller requests and
receive the same provider input count. The tool result must preserve all 120
JSON rows. In sessions without compaction, all three later turns must retain
the exact message-array prefix through that result. The probe checks adjacent inputs:
one below the trigger where neither client compacts, and one at the trigger
where the direct and uncompressed clients compact on the same turn at the same
`pre_tokens`. Provider-only mode must not compact in the latter case. This verifies the client's
compaction behavior for the recorded fixture, not calibration against a live
Anthropic tokenizer or billing service.

## Stock Codex HTTP fallback (A5 prerequisite)

```sh
python -B tests/spikes/codex_http_fallback.py --codex /path/to/codex
```

The probe uses the built-in `openai` provider, a disposable Codex home, and a
loopback fixture. It requires a WebSocket handshake followed by a completed
HTTP/SSE Responses turn after the fixture returns 426. The `exec` routing
override is passed to the subcommand, not only to the parent command. Verified
with Codex CLI 0.147.0 on Windows. Add `--tokenfold /path/to/tokenfold` to run
through the sibling `tokenfold-proxy` binary and verify that only the HTTP
request reaches the fixture. This mode uses the real launcher preview to build
the managed argv, overrides a conflicting scratch provider and base URL, and
checks a local 426 on each owned proxy. Both modes resume the same stored thread
with ordered user messages intact and retain the `openai` provider on disk.
Add `--launcher` with `--tokenfold` to exercise the real API-key `exec` launcher
and its default stateless proxy. The probe checks unchanged scratch auth/config,
no registered run, and closed ports. For noninteractive launches it also checks
that the first resumed POST preserves the original wire bytes through the last
prior input item, the prompt cache key and the tool catalog. This does not
measure provider cache hits or require identical per-request metadata.
The plain noninteractive launcher also calls a synthetic read-only MCP tool,
checks all 36 rows as compact JSON, and verifies the resumed wire prefix
through that tool result.
On Windows, add `--interactive` to test
stock Codex and `resume --last` in a pseudoterminal. This optional spike needs
`pywinpty==3.1.2` in the test Python environment; it is not a Tokenfold
dependency. It uses a disposable native API-key login and checks that the
launcher refuses to start without one. Omit `--launcher` to use only the
interactive preview argv. None of these modes qualifies ChatGPT auth, a
WebSocket relay, or a commercial provider.

Maintainers can opt a same-repository PR into the hosted Linux checks by adding
the `named-client-loopback` label before the next normal PR CI event. The job
uses that run's CLI and proxy binaries, checksum-pinned native clients, and an
isolated loopback network. It records offline launcher evidence only; it does
not use provider credentials or publish anything.

## Sealed Vertex HTTPS transport qualification

Run manually on Linux or WSL 2 with unprivileged user/network namespaces,
`ip`, `setpriv`, OpenSSL, and Python 3. Use the absolute native proxy path
and its expected SHA-256 from the already-verified build or release manifest.
The probe does not build or fetch the proxy.

```sh
proxy=/absolute/path/to/tokenfold-proxy
sha256=REPLACE_WITH_VERIFIED_PROXY_SHA256
parent_netns="$(readlink /proc/self/ns/net)"
timeout 35s unshare -Urn -- sh -eu -c '
  ip link set lo up
  exec setpriv --no-new-privs --bounding-set=-all --inh-caps=-all --ambient-caps=-all -- \
    python3 -B tests/spikes/vertex_https_loopback.py --parent-netns "$1" --proxy "$2" --sha256 "$3"
' vertex-fixture "$parent_netns" "$proxy" "$sha256"
```

The probe refuses to open a listener outside a separate loopback-only
namespace with no default route and no capabilities. It uses two inert POSTs
against the same fictional Vertex resource, one selecting the configured
route by name and one using its literal path prefix. A fixed local CONNECT
receiver never resolves or dials the authority. Its temporary CA is trusted
only by this proxy process. The receiver verifies TLS SNI and that the
synthetic route credential appears inside TLS only; request and response
bytes must match. No real Vertex region, external DNS, system trust changes,
or provider calls are involved. This qualifies positive HTTP/TLS transport,
not live IAM, streaming, rewrites, or route refusal.

## Windows scheduled proxy recovery

The labeled Windows draft job runs a single registration-triggered action on
a disposable hosted runner. Task Scheduler starts a test-only Rust example,
not a periodic task. The supervisor launches the same-directory proxy on
loopback with an empty configuration and no persistent store. It permits
one replacement after verified startup and abnormal exit, not after startup
failure, a clean exit, or a changed proxy or configuration. Closing the
supervisor's pipe requests proxy shutdown.

The probe checks that a new healthy proxy owns the port under the same
supervisor within 90 seconds. It then removes the task and checks cleanup.
This tests supervised recovery, not Task Scheduler's restart policy,
login, standard-user installation, or a supported Windows service command.
Never run the registration path on a personal machine.

## macOS launchd identity fixture

Run `python3 -B tests/spikes/test_launchd_fixture.py -v` for synthetic
checks. These never require a service manager. Native capture is limited to
the `launchd-fixture-qualification` CI job on same-repository pull requests
with that label at event time. It requires a disposable GitHub-hosted Mac
and an active non-root GUI user. Do not run it on a personal machine.

The probe uses two temporary property lists with a random fixture label and
an inert, short-lived sleep command. It checks for a missing job, a loaded
idle definition, a same-label conflict, stale arguments and generation,
startup, and removal. It refuses ambiguous identities even during cleanup.
If verification fails, leave the runner to be discarded; don't force a
label-based unload. Only the sanitized report and checkout IDs belong in
the evidence record, never the raw manager output.

On a draft only, the additional `launchd-proxy-qualification` label opts in
to a separate real-proxy probe. It builds the locked release proxy, binds a
random loopback port without persistence, and checks that launchd replaces a
killed instance with a different healthy PID within ten seconds. It checks
the loaded job against the health PID before signaling and before removal.
If identity is ambiguous the probe fails; discard the disposable runner.
A skipped step is not evidence of recovery.

A pass describes that OS build's observed behavior. It does not establish
a stable ownership API, verify disabled overrides or qualify Tokenfold's
own startup, restart or login lifecycle.
