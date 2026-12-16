# Configuration and MCP clients

CLI flags override environment variables, which override `tokenfold.toml` / `.tokenfoldrc`, which
override built-in defaults. Boolean environment values accept `1/0`, `true/false`, `yes/no`, and
`on/off` (case-insensitive). Comma-separated environment lists ignore empty items.

## Config and data directories

| Root | First choice | Fallbacks | Files under the root |
| --- | --- | --- | --- |
| Config | `TOKENFOLD_CONFIG_DIR` | `XDG_CONFIG_HOME/tokenfold`, then `~/.config/tokenfold` | `config.toml`, `models.toml`, `filters.toml` |
| Data | `TOKENFOLD_DATA_DIR` | `XDG_DATA_HOME/tokenfold`, then `~/.local/share/tokenfold` | `retrieve/`, `ledger.db`, `trusted_filters.json` |

Set directory variables to absolute paths; empty and relative values are ignored.
Tokenfold uses the explicit roots as-is: it does not append `tokenfold` or move
existing files. Home discovery uses `HOME`, then `USERPROFILE`.

For the main config file, `--config` and `TOKENFOLD_CONFIG` take precedence.
Local CLI commands still discover `tokenfold.toml` or `.tokenfoldrc` in the
working directory before consulting the user config root. The proxy and MCP
do not discover those project files. Without `TOKENFOLD_CONFIG_DIR`, the legacy
`~/.tokenfoldrc` is tried if the user config file is absent. An explicit root
does not fall back to an older user config in another directory.

Existing file-specific settings (such as `TOKENFOLD_RETRIEVAL_STORE_PATH`,
`TOKENFOLD_ANALYTICS_LEDGER_DB`, and filter path overrides) still take precedence
over the default paths under these roots.

## Claude Code Bash output hook

To opt in on Claude Code 2.1.139 or later, run these in a trusted project:

```sh
tokenfold init --agent claude-code --output-hook --dry-run
tokenfold init --agent claude-code --output-hook
tokenfold uninit --agent claude-code --output-hook
```

This edits only `.claude/settings.local.json`, with the absolute path to the
native Tokenfold executable. It does not change MCP or global configuration.
The preview creates no files. Undo restores the original settings bytes, or
removes the file if Tokenfold created it. If the file changed after setup, undo
refuses and keeps the recovery copy. `uninit --all` removes owned hook and MCP
settings as separate transactions, not one atomic operation. A manual hook
is not adopted or removed by Tokenfold. The journal supports recovery after
process interruption, not a power-loss guarantee. Do not edit or replace
the settings or their directories concurrently with install or undo.

The [PostToolUse hook](https://code.claude.com/docs/en/hooks#posttooluse-decision-control)
folds only supported Bash text stdout when it can recover the original bytes
exactly. It accepts the plain Bash result with or without the
`noOutputExpected: false` field seen on Claude Code 2.1.178. It leaves stderr
and other fields alone; quiet commands and unfamiliar result shapes pass through. Unsupported,
secret-matching, or oversized events are unchanged; the hook does not log,
store, or send their contents. This is not redaction: Claude Code or its host
may already have observed the original output before the callback. Freshness
relies on Claude Code delivering the callback, not on replay detection.
Input is capped at 256 KiB, with a 250 ms
cooperative budget for optional work. That budget cannot interrupt blocked
stdin or stdout; the host's `timeout` limits the hook invocation.

## MCP over loopback HTTP

The proxy can serve the same MCP tools as stdio, except for workspace file
reads. The endpoint is off by default. For Claude Code or Codex, use
`tokenfold launch claude --mcp` or `tokenfold launch codex --mcp`. The launcher
registers tools for this session only, without editing agent settings or
granting tool permissions. The endpoint shares the launched proxy's active
store, including in-memory sessions. This does not enable original storage.
Only launch trusted agents and subprocesses: they can inherit the temporary
token. Do not combine this mode with a service profile or proxy token file.
For a separate stdio server, `tokenfold doctor` compares configured stores
without printing paths or testing a live connection.

For a standalone proxy, supply `--mcp-http` explicitly on the
command line and use a dedicated private token file (one line, 1–1024 visible
ASCII characters without spaces), or set `TOKENFOLD_PROXY_TOKEN`.

```sh
tokenfold-proxy --bind 127.0.0.1:8787 --upstream https://api.openai.com \
  --mcp-http --token-file /path/to/private-token
```

Point a [Streamable HTTP](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports)
client at `http://127.0.0.1:8787/mcp`. Send `X-TokenFold-Proxy-Token` on every
request, even locally. Use `Content-Type: application/json` and
`Accept: application/json, text/event-stream`. A supplied Origin must match
the local Host. The endpoint accepts one JSON-RPC message per POST, returns
JSON for requests and an empty 202 for notifications. There is no session
ID or server-initiated GET stream. After initialization send the negotiated
`MCP-Protocol-Version` (2025-11-25, 2025-06-18 or 2025-03-26).

Only enable this for trusted local clients. The token grants access to the
proxy's retrieval store, authorized namespaces, host-enabled evidence search
and analytics. HTTP calls share the proxy's retention settings and retrieval
counters. They do not launch the CLI, contact the provider, or enable
`tokenfold_read`, even when stdio workspace access is enabled. The listener
must use loopback TCP; Unix sockets, launcher reuse and remote binds are
not supported for this endpoint. Ordinary local proxy routes keep their
own authentication rules.

## MCP stdio clients

Tokenfold serves newline-delimited MCP JSON-RPC on stdio:

```sh
tokenfold mcp serve
```

The server targets the [MCP 2025-11-25 protocol](https://modelcontextprotocol.io/specification/2025-11-25/schema).
The [MCP registry descriptor](../server.json) specifies the same `mcp serve`
command through the versioned `tokenfold` npm binary. A descriptor in the
repository does not mean that version has been published to the MCP Registry.

Claude Code project configuration (`.mcp.json`), also installed by
`tokenfold init --agent claude-code`:

```json
{
  "mcpServers": {
    "tokenfold": {
      "command": "tokenfold",
      "args": ["mcp", "serve"],
      "env": {}
    }
  }
}
```

This project-scoped shape follows the [Claude Code MCP configuration](https://code.claude.com/docs/en/mcp).

### Project MCP hosts

Run `tokenfold init --detect --json` to list host IDs with a known project
file or executable on PATH. Use `--agent <id>` to filter. This check neither
runs the hosts nor reads their configuration contents. A match is not proof
that the host is installed, enabled or trusted.

```sh
tokenfold init --agent cursor --mcp --dry-run
tokenfold init --agent cursor --mcp
tokenfold uninit --agent cursor
```

These project-only targets require `--mcp` on install except for `grok-build`. They register
`tokenfold mcp serve` over stdio. Ensure that the host resolves `tokenfold`
to the intended executable. Installation does not grant tool approval.

| Agent ID | Project file | Server map |
|---|---|---|
| `cursor` | `.cursor/mcp.json` | `mcpServers` |
| `gemini` | `.gemini/settings.json` | `mcpServers` |
| `grok-build` | `.grok/config.toml` | `mcp_servers` |
| `kilo` | `.kilo/kilo.jsonc` | `mcp` |
| `opencode` | `.opencode/opencode.json` | `mcp` (OpenCode 1.x) |
| `qwen` | `.qwen/settings.json` | `mcpServers` |
| `roo` | `.roo/mcp.json` | `mcpServers` |
| `vscode` | `.vscode/mcp.json` | `servers` (editor-managed) |
| `zed` | `.zed/settings.json` | `context_servers` |

Let Kilo, OpenCode or Qwen migrate existing project settings before installing.
Tokenfold supplies schema or version metadata for new files only. If the host
rewrites an existing file, automatic undo will refuse to discard those changes.
Qwen can list the server as pending approval; review it in the client.

Use a trusted project only. For these eight targets Tokenfold refuses
an existing unowned registration. Kilo and OpenCode also refuse alternate
project config files that could shadow the managed one. The original bytes
and ownership record live in the private Tokenfold data directory. These
backups may include secrets. Uninstall checks the entire installed file
before restoring it; if it changed, preserve your edits separately and
resolve the conflict before retrying. `uninit --all` includes owned
registrations in this project, not global ones. Claude Code and Codex have
their own options and ownership rules below.

### Serena companion

In a trusted project, install Serena separately and verify that `serena`
on the host's PATH is the executable you intend to run. Preview one of:

```sh
tokenfold init --companion-mcp serena --dry-run
tokenfold init --agent codex --companion-mcp serena --dry-run
```

Omitting `--agent` with this option selects Claude Code. Remove `--dry-run`
to register **both** servers. Tokenfold does not download or start Serena.
The host can launch `serena start-mcp-server --context claude-code --project-from-cwd`
(or `--context codex`) and grant it access to the working project. Check host
permissions before enabling it.

The installation manifest records the companion. A conflicting entry is
not replaced. To change the companion selection, first run
`tokenfold uninit --agent claude-code` or `tokenfold uninit --agent codex`
in the same scope. This removes both owned registrations together, not a
separately configured Serena server. If either entry was edited, resolve
the conflict before retrying. Keep the Tokenfold data directory private.

### Claude Code in VS Code

In a trusted project, start your trusted Anthropic proxy on 127.0.0.1:8787
first. Preview and apply the project route, then restart Claude Code:

```sh
tokenfold init --agent vscode-claude --dry-run
tokenfold init --agent vscode-claude
# Close Claude sessions and remove the route before stopping the proxy:
tokenfold uninit --agent vscode-claude
```

This sets `env.ANTHROPIC_BASE_URL` in `.claude/settings.local.json` for
**both the extension and CLI**. It does not change VS Code user settings,
start a proxy, check its identity or store a provider key. Another listener
on this port could receive credentials and requests. Keep the file out of
version control and the Tokenfold backup directory private. Check the
effective [Claude settings](https://code.claude.com/docs/en/settings)
before use; managed settings can take precedence.

Optionally add `--1m` (requests `sonnet[1m]` on eligible accounts) and
`--tool-search auto:20` to both init commands. Tool search accepts true,
false, auto or auto:N (0-100); an existing shell ENABLE_TOOL_SEARCH skips
that setting. Conflicting local values are not overwritten. Uninstall before
changing options, installing a Claude output hook or using a temporary
project route. Uninstall restores the original bytes and refuses to
overwrite subsequent edits.

### Durable Codex configuration

Run in a trusted project with the native CLI installed in its permanent
location. Preview first. This does not grant Codex project or hook trust.

```sh
tokenfold init --agent codex --mcp --dry-run
tokenfold init --agent codex --mcp
tokenfold doctor --agent codex --json
tokenfold uninit --agent codex
```

By default the target is `.codex/config.toml`. Add `--global` to both
install and undo for the user's `CODEX_HOME/config.toml` (normally
`~/.codex/config.toml`). Use an absolute path for `CODEX_HOME`. Select
one or more options together; with none specified only MCP is installed.

- `--mcp` registers the absolute executable with `mcp serve` over stdio.
- `--global --route` is user-wide. Codex strips provider settings from
  project files even in trusted projects, so project routing is refused.
  The global option selects the built-in OpenAI provider and sets `openai_base_url`
  to `http://127.0.0.1:8787/v1`. This does not start or authenticate a proxy.
  Only use it on a private host where you control that listener and its
  upstream. Another process on that port could receive credentials and
  prompts. Remove routing before stopping the proxy. Prefer `tokenfold launch
  codex` for a temporary route.
- `--hook` (Linux only) adds a SessionStart command for the existing
  [user service](service.md). Install it first with the sibling
  `tokenfold-proxy` and `$HOME/.config/tokenfold/tokenfold.toml`. The hook
  requests startup, not readiness, and does not install or replace a service.
  Review and approve the command in Codex before relying on it. Tokenfold
  never grants trust. For a global hook, undo recognizes and removes the
  matching Codex 0.147.0 approval stanza only when every other byte matches
  the installed file. Project hook approval lives separately in user settings;
  review that permission in Codex after removing the project hook.

These options share one fenced block. The original bytes and ownership
journal live in the private Tokenfold data directory. Conflicting keys or
edited settings prevent replacement. Undo the entire installation before
changing options. If the file drifted, preserve your edits separately and
restore the installed version before undoing. Project `uninit --all` does
not remove a separate user installation. The doctor JSON field
`agent.installation` reports each scope, not whether Codex trusted the file.

For manual user configuration instead, edit `~/.codex/config.toml` or run
`codex mcp add tokenfold -- tokenfold mcp serve`:

```toml
[mcp_servers.tokenfold]
command = "tokenfold"
args = ["mcp", "serve"]
enabled = true
```

The server exposes `tokenfold_compress`, `tokenfold_inspect`, `tokenfold_detect`,
`tokenfold_retrieve`, and `tokenfold_stats`. `tokenfold_detect` takes a `content` string
and returns only its detected kind without storing the input. `tokenfold_retrieve` and
`tokenfold_stats` intentionally read only their listed
environment overrides; MCP compression arguments do not load a project config file.

### Record usage for local compression

When local analytics is enabled, a successful TCP loopback `POST /v1/compress`
can return a one-use `turn_id`. If your application sends the compressed input
to a provider itself, submit its usage to the same proxy via `POST /v1/usage`
using the normal proxy credentials. Replace the example ID with the returned ID:

```json
{"turn_id":"0123456789abcdef0123456789abcdef","provider_usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12}}
```

A successful submission returns `{"recorded":true}` and adds one local ledger
row. Counts are client-reported, not verified billing evidence. The proxy retains
only pending accounting metadata in memory, not the input. IDs expire after 15
minutes, eviction (1,024 pending turns), or restart. Keep IDs private.
Unsubmitted turns do not create ledger rows. Forwarded requests already record
usage separately; do not submit them twice.

Malformed reports return 400 without consuming the ID. Disabled analytics or
non-loopback access returns 403 after authentication. Unknown or consumed IDs
return 404. A ledger write failure returns 500 and consumes the ID to avoid
double counting. Neither endpoint contacts a provider.

### Attribute proxy requests

Set any subset of `--attribution agent=reviewer,project=project-73,tag=team-a`.
The optional tag is ledger-only; use `tokenfold gain --by-tag` to compare groups.
This disables automatic proxy reuse. Labels are 1-128 ASCII characters, starting
with a letter or digit and continuing with letters, digits, dots, underscores or hyphens.

Clients can override the project with `X-TokenFold-Project: widget` or
`/p/widget/v1/messages`. If both are present they must match. The proxy removes
the header and prefix before forwarding and preserves the query. Nested prefixes
and prefixed control routes are rejected.

These are untrusted accounting labels, not authorization or tenant boundaries.
Measurement events and the optional ledger use stable opaque IDs, hashing even
prehashed labels. The private attempt log omits both IDs. Avoid sensitive labels:
hashing does not prevent guessing, and clients may log paths.

### Group MCP savings by session or agent

With local analytics enabled, callers can attach optional `session_id` and
`agent_label` strings to `tokenfold_compress`. Each must be nonblank, at most
128 UTF-8 bytes and free of control characters. For example, send these
tool arguments when compressing a worker's output:

```json
{"content":"job complete","session_id":"run-73","agent_label":"reviewer"}
```

Call `tokenfold_stats` with `{"group_by":"session_agent","window":"24h"}`
to compare workers within each session. Use `session` or `agent` for a single
dimension. Omit `window` for all retained records. Do not combine grouping
with `scope`. Grouped results contain only `groups`, each with `label`,
`requests`, `raw_tokens`, `compressed_tokens` and `saved_tokens`. Savings are
net per group, excluding projections. Calls without `group_by` retain the
usual summary format.

The ledger stores opaque labels (the first 16 lowercase hex digits of SHA-256
over the supplied UTF-8 bytes), not the input names. Pair labels are
`session:agent`. Missing values, including those in older rows, use `unknown`.
When the proxy shares the same ledger, forwarded requests with an explicit
`X-TokenFold-Session-Id` use the same session hash. Other writers' rows count
too. These are correlation hints, not authorization or anonymous identifiers:
use non-sensitive, unique values. They do not enable analytics, change
compression or grant access to stored content.

### Opt-in workspace reads

To expose `tokenfold_read`, set both variables in the MCP server's trusted host environment:

| Variable | Value |
| --- | --- |
| `TOKENFOLD_MCP_READ` | Exactly `1`. Otherwise the tool is hidden and cannot be called. |
| `TOKENFOLD_MCP_READ_ROOTS` | One to 16 existing absolute workspace directories, separated like `PATH` (`:` on macOS/Linux, `;` on Windows). Invalid roots prevent startup. Choose trusted paths and ancestors; do not authorize home directories, system directories, or directories writable by untrusted users. |

Call with `{"path":"src/notes.txt"}`. The path is relative to the first configured
root, with `/` separators on all platforms; pass `"root":1` to select the second root.
No client argument can add roots. The tool rejects absolute paths, traversal, symlinks,
Windows reparse points, alternate file streams, hard links, and other non-regular files. It reads a whole
UTF-8 text file up to 256 KiB without truncation. `structuredContent` contains `content`
and the standard `report` receipt. Text is unchanged except for mandatory secret redaction;
the tool does not write files, store originals, or contact a provider. Redaction is not a
substitute for restricting roots to files you are willing to share with the MCP client.
On Linux, the opt-in feature requires a kernel that allows `openat2` (5.6 or newer);
on macOS, use macOS 11 or newer. The rest of the MCP server does not require this opt-in.

### Recoverable pruning

For recoverable MCP pruning, configure `TOKENFOLD_RETRIEVAL_STORE_PATH` in the host's
MCP server environment. Compression and retrieval use this same trusted root, including
after restart. A tool argument cannot select another root. Without an override, both use
the default persistent store. Enabled pruning requires the `filesystem` backend, and configured
`TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES` restricts writes as well as reads. A request
for another root or an unauthorized namespace returns a tool error before any write.
Set the lifetime of MCP pruning originals with the host's `--retrieval-ttl-secs`
flag or `TOKENFOLD_RETRIEVAL_TTL_SECONDS` environment variable. The flag wins.
The default is seven days; pruning refuses a lifetime below one day. Tool
arguments cannot override this setting.
This is explicit payload/retrieval integration, not automatic history mutation or tool replay.

## Compression deadline

```toml
[policy]
deadline_ms = 250
```

The budget stops optional compression at checkpoints and keeps the last verified
output. Zero runs no optional transforms; mandatory redaction still applies.
This is not a whole-request timeout: admission, mandatory screening and baseline
token counting, and explicit codec work can still take longer than this budget.
For optional lossless candidates and pruning, the bundled tokenizer only splits
work at boundaries that preserve its exact token count. If an input cannot be
split safely, the pipeline keeps the last verified bytes rather than estimating
or storing original items for an unverified prune.
Column folding and its round-trip check can stop early to leave time to discard
unfinished JSON trees. A canceled check cannot approve the folded output.
The legacy JSON dictionary encoder and verifier also stop on the same deadline
when an older caller enables them.
Opt-in schema compaction and its key-order and protected-byte checks stop on
the same deadline. Incomplete checks retain the last verified request.
On provider forwarding, one compression clock covers request-shape inspection
and the observation adapter's envelope and requested receipt counts. Expiry
still permits mandatory redaction. An unverified rewrite is not sent or
recorded in the session ledger.
When forwarding compression has a configured deadline, the proxy initializes
its default tokenizer before listening. With bundled tokenizers enabled, it
also loads the trusted model table at startup and initializes CL100k if a model
selects it. Invalid overrides still fail when a compression request needs the
table. Other local tokenizer backends are still lazy. Whole-body forwarding
on `/v1/messages` consults the Anthropic model table even if the request omits
`system`.
`wrap` defaults to 250 ms for local work after the child returns. The CLI,
MCP, and proxy otherwise have no compression deadline unless configured.
MCP and proxy use only host configuration and environment, not project discovery.
Any configured proxy compression deadline, including zero, disables automatic
launcher reuse for both the launch and the serving proxy.

Workflow tags (`workflow`, `workflow-*`, `system-reminder`, and
`task-notification`) keep the containing unit byte-exact apart from mandatory
secret redaction, including when a tag is escaped in JSON. They do not grant
authority or change the detector's content classes. `wrap` skips its own
filters for tagged captures. With RTK, it can recover hidden tags only when
`--rtk-capture-raw` produces a complete original capture. Explicit TOON output
is refused for these protected units because it would change the bytes.

A timeout records `deadline` in the receipt and the proxy's
`X-TokenFold-Skip-Reason`. The deadline does not replace the upstream HTTP
timeout. A positive deadline that expires before an explicitly requested TOON
output is verified refuses the call; it does not return JSON or write a
retrieval entry. With automatic input format, classifying and validating
generic JSON containers uses that same deadline. A deadline of zero still
disables optional transforms without skipping the requested codec. The
deadline cannot interrupt the TOON library's
encode/decode calls or an already-running atomic storage operation.
If an already-verified retrieval candidate commits just after the deadline, its
markers are retained rather than orphaning the stored originals.

## Compression size thresholds

```toml
[policy]
min_unit_tokens = 0
min_lossy_tokens = 0
min_items = 0
shell_lossy_min_chars = 0
```

Zero disables that threshold. An input at the minimum qualifies.

| Key | What it gates |
| --- | --- |
| `min_unit_tokens` | Optional compression by the original unit's local token count. For observation compression the gate is per tool-result unit, not a count of the provider envelope. Mandatory redaction still runs. |
| `min_lossy_tokens` | Optional lossy stages by the original unit's local token count. Lossless compression can still run. |
| `min_items` | Recoverable JSON pruning by the number of items in each candidate array. The built-in pruning safety minimum remains in effect. |
| `shell_lossy_min_chars` | Native lossy shell-output transforms and bounded `wrap` filters by Unicode character count. It does not configure an external RTK process. |

MCP and proxy load these thresholds from host settings, not discovered project
files. The proxy's existing observation minimum-byte flag remains independent.
Pruning excluded by these thresholds does not implicitly store the full input.
When a receipt lists a lossy stage skipped by a configured size gate, it uses
the existing `disabled_by_user` reason.

## Provider observation roles

```toml
[policy]
compress_user_messages = false
compress_system = false
```

Provider observations select tool results by default. These independent opt-ins
also allow lossless compression of older user text or system/developer
instructions. Assistant text, reasoning, media, and tool metadata are not
eligible as role text. The newest user text remains protected unless the caller
explicitly clears the adapter's latest-user protection.

The provider observation adapter leaves matched `Read`, `Edit`, `Write`,
`MultiEdit`, `NotebookEdit`, and `retrieve` results inline. Add exact,
case-sensitive names in trusted configuration:

```toml
[policy]
exclude_tools = ["read_repository_file"]
protect_reads = true

[policy.tools.lookup_fixture]
skip = true

[policy.tools.search_records]
max_items = 12
keep_ratio = 0.5
```

`skip = true` adds a protection; `skip = false` cannot remove one.
An auto-discovered worktree config cannot replace the trusted exclusion list.
If a parallel batch includes an excluded tool, the adapter keeps the whole
batch byte-for-byte after mandatory secret redaction. Provider SDK calls can
also add names with `policy.exclude_tools` (Python) or `policy.excludeTools`
(TypeScript); these lists cannot clear trusted exclusions. With a nonempty
exclusion list, a missing or blank tool name also preserves the batch.
A Responses continuation without its initiating call stays inline even if
the output supplies a name.

To share exclusions by result kind, save a local UTF-8 TOML file:

```toml
version = 1
[[protect]]
kind = "json_text"
tool = "search"
```

Review the file, calculate the SHA-256 of its exact bytes, then put the
absolute path and lowercase digest in trusted configuration:

```toml
[policy.protection_pack]
path = "/opt/tokenfold/protect.toml"
sha256 = "<replace with 64 lowercase hex digits>"
```

The CLI, proxy and SDK clients load the rules at startup, not on each request.
Auto-discovered project settings cannot select a pack. A missing file, changed
digest or invalid rule fails initialization. Use a regular file (not a symlink)
of at most 64 KiB and 1–256 unique rules. Each rule matches both a case-sensitive
tool name and a result kind: `json_text`, `json_object`, `build_log`, `diff`
or `prose`. A single `*` matches any value in that field. An unresolved tool
name cannot override a matching kind. Matched batches stay out of provider
unit compression; mandatory redaction still applies. These are data-only
exclusions, not executable plugins, shell filters or a way to grant access.
The effective rules contribute to the tool exclusions digest without recording
the names in the feature snapshot.

For an already authorized pruning request, a matched tool's `keep_ratio`
overrides the request's general ratio. `max_items` caps the number of inline
items across eligible arrays in that result. Protected items are never dropped
to fit the cap, so they can make the result exceed it. Reversible references do
not count as inline items. Lossless requests ignore both pruning limits, and
excluded or protected file reads are not pruned.

`protect_reads` defaults to `true`. In pruning modes, recognized file reads
such as `read_file`, `read_text_file`, and namespaced MCP equivalents stay
inline unless the matched call supplies one explicit JSON, JSONL, NDJSON, CSV,
or TSV path and the result meets the existing structured-result checks.
Code paths, ambiguous paths, and multi-file reads stay inline. Set
`protect_reads = false` in trusted configuration to disable this additional
guard, not the built-in or configured exclusions. The SDK controls are
`policy.protect_reads` (Python) and `policy.protectReads` (TypeScript).

To offload older complete snapshots, set `read_lifecycle = true` in trusted
`[policy]` or use `policy.read_lifecycle` (Python) / `policy.readLifecycle`
(TypeScript) for reversible provider preparation. This requires an authorized
evidence store and retrieval tool. It does not enable either one. The model
sees a retrieval marker instead of the earlier data, so leave it off when
comparing versions. The marker restores the exact prior result text while the
evidence is retained.

The match requires two eligible, single-result `read`, `read_file` or
`read_text_file` calls with the same tool and identical absolute data path,
no range arguments, and complete JSON object or array results. It never
opens a file. Ambiguous batches, protected tools (including `Read`), frozen
history, error results and recognized partial responses do not qualify.
Other configured compression rules still apply independently.

In Chat Completions, tool results must match the preceding assistant's call
IDs exactly and in order. An incomplete batch, duplicate ID, or result with
no matching call is left unchanged by the observation adapter. Results can
be strings or arrays of text parts. Each rewritten part keeps its position and
metadata; ordinary notes stay inline. A malformed, non-text, or explicit cache
breakpoint part keeps the whole parallel batch unchanged. Recognized build
logs can be folded only when the exact text round trip and savings are verified;
they do not produce retrieval references.

The flags apply to explicitly selected Rust provider adapters, the
[proxy observation routes](#provider-observation-routes), and local Chat
Completions and Anthropic Messages compression through CLI `compress` and
`inspect`, MCP, and proxy `/v1/compress`. They do not enable new forwarding
routes. Set them in trusted configuration; an implicitly discovered worktree
file cannot opt the CLI in. Use `--config` or `TOKENFOLD_CONFIG` to explicitly
select a file.

Local provider-unit receipts use additive schema **2.1** when they have unit
diagnostics. These list JSON Pointer locations, roles, eligible tool names,
token counts and SHA-256 hashes of the encoded values after mandatory redaction,
elapsed time and either a lossless proof or a skip reason. A reverted unit
reports identical before/after values and counts toward `reverted_units`.
Whole-payload counts are measured on the complete input and returned output,
not added up from units. Native receipts with fidelity use schema 2.2 whether
or not they include unit diagnostics; legacy core receipts retain 2.0/2.1.
Rust callers that already hold an authorized, redacted provider body can use
`observation::compress_observations_with_receipts` for the same diagnostics
across Chat Completions, Anthropic Messages, Responses and Gemini. The regular
observation entrypoints do not calculate unit hashes or counts.

## JSON representation

The 0.7 default for native compression is `json`. After mandatory secret
redaction, it minifies JSON without changing its data or requiring a decode
step. Already-compact JSON can come back unchanged. Use
`tokenfold compress --representation folded` for column
folding with inline values. It never emits a value dictionary. If the receipt
shows that `json_field_fold` was applied, `tokenfold decode` restores the
compact original. If it wasn't applied, the JSON remains readable as-is.
Explicit folding refuses input that already uses Tokenfold frame syntax;
use the default JSON representation to treat those fields as literal data.

The local proxy's `/v1/compress` endpoint and MCP accept
`"representation":"folded"` in their arguments. On the forwarding path,
the proxy operator must opt in with `--representation folded`;
this only changes eligible text, not the provider envelope.

## Compression fidelity

Fidelity controls what may be removed, independently of how JSON is represented.
Mandatory secret redaction runs in every mode.
Payload redaction uses compact masks when a descriptive marker would increase
byte size or the local token count. An unsafe mask is refused rather than
releasing the original credential.
Optional compression candidates must not increase payload byte size, even if
they save tokens. Byte-growing prune candidates are refused before publishing
per-item retrieval evidence.

| CLI mode | What can leave the payload |
| --- | --- |
| `--fidelity lossless` (default) | No data is pruned. The default JSON representation remains readable; explicit folding needs decoding. |
| `--fidelity reversible` (`--prune` is an alias) | Selected JSON array items are replaced by retrieval markers only after all marked items have been accepted by the durable evidence store. Failed storage keeps the items inline. |
| `--fidelity lossy --allow-unrecoverable` | Selected JSON array items are removed without a marker. Do not use this when you need to recover the original. |

Use `--keep-ratio` (the approximate share to retain) or `--target-tokens`
with a pruning mode. Pruning never replaces or removes rows with recognized
structural error fields, regardless of the ratio, for example `"success": false`, a positive
`error_count`, an HTTP error status, or an explicit error severity. An
unreachable hard target does not authorize dropping them. When a lossless
fold is selected instead, those rows can still be decoded as ordinary JSON.
Repeat `--preserve PATH` for arrays that must stay intact.
Repeat `--preserve-pattern REGEX` to protect matching rows. Patterns match
decoded JSON keys and scalar values. If pruning would drop a matching row,
Tokenfold keeps that entire array inline and adds a receipt warning, without
writing per-row retrieval entries for that array. An independently authorized
whole-input backup is unaffected. Other arrays can still be pruned. Patterns
are limited to 32 expressions and 4,096 bytes total; they do not enable pruning.
The MCP and local `/v1/compress` option is `preserve_patterns` (an array of
strings). This is separate from the legacy path-based protection.
Trusted config can set `[policy].keep_ratio = 0.7` as a default for the CLI,
MCP, and local proxy. It is a best-effort retention hint, not a hard output
limit. The value must be greater than zero and at most one.
An explicit request ratio wins, followed by the direct policy setting and
then the selected savings profile. None of these defaults grant pruning
permission, and lossless requests ignore them.
Provider request envelopes are not pruned. With an explicit OpenAI or
Anthropic format, reversible pruning can reduce eligible tool-result text
when the request already declares a compatible retrieval tool. This mode
does not inject that tool or store the whole provider request.
`--require-target` exits 7 if the
target cannot be verified with an exact count; it writes the receipt but
publishes neither the payload nor pruning evidence or a whole-input backup.
TOON cannot be combined with pruning. Explicit TOON compression refuses output
that would exceed the original input's byte size or local token count, or whose
round trip changes JSON literals, including a decimal it would round. Refusal
writes neither a payload nor a retrieval entry.

MCP accepts `lossless` and `reversible` only and uses the host-configured
retrieval store. The local proxy also refuses irreversible requests, and
reversible pruning requires `X-TokenFold-Store-Originals: true`.
Reversible pruning refuses a namespace outside the configured retrieval
allowlist.

Native compression receipts use schema 2.2. The `fidelity` field records
the permission requested, not proof that pruning ran. Check `pruning.applied`
and `pruning.evidence_refs` for standalone data, or per-unit fidelity and the
retrieval report for provider tool results. The evidence count includes only
references published by this run, not existing input markers. A preview
reports projected drops, but it publishes no evidence. In `wrap`, the field describes
Tokenfold's core compression stage, not an external filter or command capture.

### Named savings profiles

To reuse a measured and approved set of savings defaults, select exactly one
profile in trusted config (an explicit `--config`, an environment-selected config,
or the user-global config). For example, with illustrative measurements:

```toml
[policy]
savings_profile = "reviewed-feed"

[policy.savings_profiles.reviewed-feed]
quality_score = 0.98
cost = 0.01
approved_by = "compression-reviewer"
keep_ratio = 0.70
target_tokens = 1024
```

The selected profile needs a named approver, measured quality of at least
`0.95` on a 0–1 scale, a finite nonnegative measured cost, and at least one
of the two savings settings. Unselected profiles are inactive. Removing
`savings_profile` restores the previous defaults; it does not change the
`conservative`, `balanced`, or `aggressive` preset.

Existing targets and explicit or direct policy keep ratios take precedence in
the CLI, MCP and local proxy. The keep ratio is only used when a request separately opts
in to pruning, with all existing retrieval and fidelity requirements still
enforced. Provider forwarding defaults to lossless; see [reversible forwarding](#opt-in-to-reversible-provider-forwarding).
`tokenfold config show` reports the selected name and effective sources
without showing the approval identity or measurements. A config found
automatically in a project directory cannot select a profile.

## Model output reserve

```toml
[policy]
reserve_output_tokens = 4096
```

The default is zero (off). For a recognized OpenAI or Anthropic request with a
model ID in the [bundled model table](../crates/tokenfold-core/models.toml), a
nonzero reserve caps the input budget at the model context window minus the
reserve. A lower explicit input target wins. Unknown models and generic JSON
keep their original budget. The reserve never changes the provider's generation
parameters and does not guarantee how many tokens the provider will count.

The CLI requires trusted configuration for this setting, as do MCP and the
proxy. For MCP and proxy `/v1/compress`, pass the complete provider envelope
as `content`: the `messages` shortcut has no model ID. To override limits for
exact model IDs, put a `models.toml` containing
`[models."<model-id>"]` tables in `$TOKENFOLD_CONFIG_DIR` or the normal user
configuration directory. Use the same fields as the bundled table without
its top-level dates. Model overrides are read once per process when needed.
For a matched provider request, the selected local encoding also drives
compression and unit counts, even when the reserve is off. Approximate
models and overrides with `is_exact = false` are reported as estimates.
Provider envelopes without an unambiguous registered model also report a
local fallback estimate; it cannot satisfy a required exact target.
For an estimated count, a requested budget reports `best_effort` rather than
`met`, even below the target. A reserve that leaves no input budget still
reports `unreachable`.
These counts describe the serialized input, not provider framing or billing.

The explicit Rust Gemini GenerateContent adapter can take the model ID from
the route via `compress_gemini_observations_with_receipts`. For Gemini,
`context_tokens` is the independent input limit: a valid output reserve does
not subtract from it. If the reserve exceeds `max_output_tokens` or a hard
target cannot be verified from the local estimate, the adapter keeps the
baseline. No generation parameters are modified. Proxy forwarding uses its
separate [Gemini route opt-in](#gemini-native-forwarding).

For OpenAI-compatible local requests that name
`HuggingFaceTB/SmolLM2-135M-Instruct`, an opt-in Rust build can use the
[pinned SmolLM2 tokenizer](../crates/tokenfold-core/tokenizers/README.md).
For example, build the CLI with
`cargo build --locked -p tokenfold-cli --features tokenfold-core/hf-tokenizer`.
It counts UTF-8 text with the tokenizer's full vocabulary, without added tokens,
padding, truncation, or a chat template. The serialized request count is not the
serving engine's prompt count. Default builds use an approximate fallback with
an adjustment for ASCII digits. It cannot pass a required target. Token
counting never downloads model assets.

## Explicit provider shape on `/v1/compress`

Set `shape` in the JSON request body to `openai_chat`, `anthropic_messages`, or
`openai_responses` to select the provider adapter without auto-detection. Pass
the complete provider envelope as a JSON **string** in `content`; the response
contains the prepared `content` and its `report`. For example:

```json
{"shape":"openai_responses","content":"{\"model\":\"gpt-4o\",\"input\":\"Hello\"}"}
```

Chat and Anthropic also accept the existing `messages` array instead of
`content`. For signed Anthropic thinking, use the full `content` string so the
transmitted block can be kept byte-for-byte. Do not combine `shape` and `format`.
The endpoint rejects invalid JSON, duplicate keys in the provider envelope, and
envelopes that do not match the selected shape. It never sends the request
upstream; local redaction, budgets, retrieval consent and session rules still apply.

## Compressor controls

```toml
[compression]
compressors = ["json_minify", "json_field_fold"]
disabled = ["json_field_fold"]
```

The CLI and proxy accept comma-separated `--compressors` and `--disable` flags.
The MCP `tokenfold_compress` and `tokenfold_inspect` tools accept the same controls
as arrays of strings, for example `{"compressors":["json_minify"]}`.
An allowlist narrows the compressors selected by the preset and format; it does
not opt into experimental or pruning behavior. A disable always wins, and
`compressors = []` in config or MCP runs no optional compressor.
Effective compressor restrictions disable automatic launcher reuse, so a launch
cannot silently inherit different controls from an existing proxy.
New launchers require the current reuse contract revision in both the proxy's run
record and `/health`, even when the package versions match. Older launchers retain
their previous behavior. Update both binaries and restart the proxy to use the
new check.

With the default compressor settings, OpenAI Responses and Anthropic Messages
can compact repeated tool-output lines, complete two-state pip download bars,
complete package progress updates and supported colorized Rust compiler diagnostics.
The proxy looks for at least three adjacent identical nonblank lines or a supported
terminal pattern in the first 16 KiB. It requires newline-terminated text, exact
restoration and at least 50% byte savings on the tool text (25% for package updates and Rust
diagnostics, which retain all visible text with a [rustc colors v1] trailer). Counts use
`__tf_lines1__` and pip uses `Pip output (terminal v1):`. For complete `Packages: +N` redraws,
`Progress v1` preserves the first and final updates and omits the unchanged
resolved count from intermediate updates.

The same defaults compact sorted, unique relative paths with one shared extension
and at least two directory components per path. Listings must have at least two
directory groups averaging four or more files each, with at least one-third byte
savings. Listings start with `Exact paths (brace expansion):`. The first entry
and the last two entries stay literal. In the middle, `src/lib/{read,write}.rs` represents `src/lib/read.rs`
and `src/lib/write.rs`. This is data, not a shell command. Use `tokenfold decode`
to recover the complete listing, including older `Paths (brace expansion v2):` frames.

All these formats are inline;
no retrieval store is needed. Custom compressor selections, explicit disables,
folded representation and stabilization bypass this automatic policy.
Use `--disable native_folds` to opt out of automatic tool-text folding.

To try counts on less repetitive output, use the separate lossless proxy recipe:

```sh
tokenfold-proxy --representation folded --compressors line_runs --experimental-line-runs
```

All three flags must be explicit. Only `path_fold` (adjacent sibling paths)
and `terminal_cleanup` (supported terminal styling) may be added, for example
`--compressors line_runs,path_fold,terminal_cleanup`. Unsupported escape
sequences stay inline. Explicit disables take precedence. Use a decoder
that supports `__tf_lines1__` and the selected path and terminal frames.
These formats are visible to the model and can affect answers.

For lossless OpenAI Responses and Anthropic Messages tool results, these proxy
flags opt into mixed text and log folding. Use both flags on the
proxy process; a config or environment allowlist alone does not opt in.

```sh
tokenfold-proxy --representation folded --compressors mixed_sections,log_field_fold,json_minify,json_field_fold
```

All four IDs must remain allowed because a mixed frame can contain both
JSON and log folds. Disabling any one turns off this mixed-text path.
Append `,terminal_cleanup` to the same list to fold repeated terminal styles
in eligible shell output. Omitting or disabling it leaves that step off.
Repeated lines in source code, patches, tables, markup and configuration
can use the same fold. It does not remove function bodies or summarize text.
The allowlist still restricts other routes. The model sees the folded
text; the local inverse must recover the exact original bytes. This is
not a guarantee of equal model answers or of token savings on every input.

Known IDs: `mixed_sections`, `json_minify`, `json_field_fold`, `json_value_dict`,
`schema_compaction`, `log_field_fold`, `log_compaction`, `diff_compaction`, and
`json_prune`. `secret_redaction` is also a known ID but cannot be disabled.
Explicit output codecs and wrap's separately configured filters are not compressor
IDs.

Experimental `diff_compaction` requires complete unified hunks with matching
line counts. Prose, partial patches, and mixed inputs pass through this
transform unchanged, even with an explicit Git diff format. Verified patches
retain Git file metadata and end-of-file markers but can still lose context
and, in change-summary mode, change bodies.

MCP and proxy settings come from the host, not discovered project files; a tool
call cannot widen the host selection. `TOKENFOLD_COMPRESSION_DISABLED` overrides
the file's disabled list, while a flag or tool call can further restrict it.
Unknown IDs on a flag exit with code 2; unknown IDs in config exit with code 5.
MCP tool arguments with unknown IDs or invalid types return a tool error.

## Environment overrides

| Variable | Value | Applies to MCP |
| --- | --- | --- |
| `TOKENFOLD_CONFIG` | Explicit config-file path | Yes; host config only |
| `TOKENFOLD_CONFIG_DIR` | Absolute user config directory | Yes; host config only |
| `TOKENFOLD_DATA_DIR` | Absolute default state directory | Yes; retrieval and analytics |
| `TOKENFOLD_COMPRESSION_MODE` | `conservative`, `balanced`, `aggressive` | No; use tool argument |
| `TOKENFOLD_COMPRESSION_TARGET_TOKENS` | Non-negative integer | No; use tool argument |
| `TOKENFOLD_POLICY_DEADLINE_MS` | Non-negative milliseconds; overrides `[policy].deadline_ms` | Yes; host only |
| `TOKENFOLD_COMPRESSION_FORMAT` | CLI format name | No; use tool argument |
| `TOKENFOLD_COMPRESSION_TASK_SCOPE` | Task-scope name | No |
| `TOKENFOLD_COMPRESSION_DISABLED` | Comma-separated compressor IDs; overrides `[compression].disabled` | Yes; host only |
| `TOKENFOLD_COMPRESSION_ENABLE` | Comma-separated transform IDs | No |
| `TOKENFOLD_COMPRESSION_EXPERIMENTAL` | Boolean | No |
| `TOKENFOLD_COMPRESSION_PRESERVE_LATEST_USER_MESSAGE` | Boolean | No |
| `TOKENFOLD_SAFETY_UNSAFE_DISABLE_REDACTION` | Boolean | No |
| `TOKENFOLD_OUTPUT_JSON` | Boolean | No |
| `TOKENFOLD_OUTPUT_NO_COLOR` | Boolean | No |
| `NO_COLOR` | Presence disables color | No |
| `TOKENFOLD_OUTPUT_QUIET` | Boolean | No |
| `TOKENFOLD_RETRIEVAL_STORE_ORIGINALS` | Boolean | No |
| `TOKENFOLD_RETRIEVAL_NAMESPACE` | Store namespace | No; use retrieve argument |
| `TOKENFOLD_RETRIEVAL_TTL_SECONDS` | Non-negative integer seconds | No |
| `TOKENFOLD_RETRIEVAL_MAX_STORE_BYTES` | Non-negative integer bytes; reserved for GC | No |
| `TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES` | Comma-separated namespaces; empty means unrestricted | Yes: retrieve and pruning |
| `TOKENFOLD_RETRIEVAL_MAX_RESTORE_BYTES` | Non-negative integer bytes; unset means unbounded | No |
| `TOKENFOLD_RETRIEVAL_BACKEND` | `filesystem` or `memory` | Yes: retrieve; pruning requires filesystem |
| `TOKENFOLD_RETRIEVAL_STORE_PATH` | Filesystem store root | Yes: retrieve and pruning |
| `TOKENFOLD_ANALYTICS_ENABLED` | Boolean | No |
| `TOKENFOLD_ANALYTICS_LEDGER_DB` | Ledger path | Yes: stats |
| `TOKENFOLD_ANALYTICS_RETENTION_DAYS` | Non-negative integer days | No |
| `TOKENFOLD_ANALYTICS_HASH_PROJECT_PATHS` | Boolean | No |
| `TOKENFOLD_FILTERS_ENABLED` | Boolean | No |
| `TOKENFOLD_FILTERS_PROJECT_FILTERS` | Project filter-pack path | No |
| `TOKENFOLD_FILTERS_USER_FILTERS` | User filter-pack path | No |
| `TOKENFOLD_FILTERS_TRUST_STORE` | Trust-store path | No |
| `TOKENFOLD_TRUST_PROJECT_FILTERS` | Boolean CI trust override | No |

The npm wrapper additionally accepts `TOKENFOLD_BINARY_PATH`; the evaluation harness accepts
`TOKENFOLD_BIN`, `TOKENFOLD_PROXY_BIN` (the paired runner's observation arms) and
`TOKENFOLD_LEARNED_MODULE`; RTK integration accepts `TOKENFOLD_RTK_BIN` and
`TOKENFOLD_RTK_DISABLED`. These are surface-specific controls rather than config-file overrides.

The paired runner's live arm additionally reads `OPENROUTER_API_KEY` (override the
name with `--live-api-key-env`). It is never logged, written to a report, or forwarded
into the proxy's own configuration; the client sends it and the proxy passes
`Authorization` through unchanged.

## Bounded, authorized retrieval

Retrieval can be constrained on two independent axes. Both are **off by default**, so an
existing installation behaves exactly as before until they are set.

**Namespace authorization.** Setting `TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES`
(a comma-separated list, or `[retrieval].authorized_namespaces` in `tokenfold.toml`)
restricts which namespaces may be read. A request outside the set is refused with
`unauthorized` — HTTP `403` on the proxy, `status: "unauthorized"` over MCP, exit code `8`
from `tokenfold retrieve`. The refusal is identical whether or not the hash exists, so it
cannot be used to probe another namespace's contents.

**Restore budget.** Setting `TOKENFOLD_RETRIEVAL_MAX_RESTORE_BYTES` (or
`[retrieval].max_restore_bytes`) caps how much one retrieval may restore. An entry larger
than the budget is refused with `over_budget` — HTTP `413` on the proxy, exit code `8` from
the CLI — reporting the whole-entry size against the limit. The entry is **never returned
truncated**: a partial JSON row presented as the original would silently corrupt the
recovered context, so the budget refuses rather than cuts.

Authorization is evaluated before the budget, so an unauthorized caller never learns an
entry's size.

### Retrieval strategy metadata

Successful HTTP and MCP retrievals include a `strategies` array of
`{"id":"json_prune","version":"1.1.0"}`-style records. The version identifies
the rule that produced the marker; older marker formats remain readable. For the CLI, use
`tokenfold --json retrieve <hash-or-marker>` to write the same metadata to
stderr. Restored bytes still go to stdout or `--output` unchanged.

Older originals with no recorded strategy return an empty array. Identical
bytes in the same namespace share a hash, so one original may list more than
one known producer. A refusal, expired entry or missing entry does not expose
strategy metadata. Upgrade all writers sharing a store before relying on
provenance; older writers may drop the new field when updating metadata.

### Restoring a payload in Rust

`tokenfold_core::retrieval_store::resolve_markers` accepts a standalone hash or
marker, JSON containing `$tf_ref` row markers, or a wrap capture ending in the
complete legacy marker line. A standalone JSON reference can be the outer
`$tf_ref` object or the inner `hash`/`alg`/`namespace` object. A wrap capture
restores the entire original rather than inserting a duplicate of the head
and tail. The result includes the marker kind and count. Plain input is
returned unchanged; use `decode` separately for a folded representation.

The resolver checks the namespace, expiry, and content hash of every stored
original. If any lookup fails or the cumulative restore budget would be
exceeded, it returns no payload. Markers inside retrieved originals are not
followed. JSON whose literals cannot be preserved is refused rather than
silently normalized.

### Leases and store upgrades

`RetrievalStore` metadata is versioned. An entry written before versioning existed carries no
lease field and cannot be shown to be unleased, so it is treated conservatively: it is never
size-evicted before its own TTL has actually elapsed, and it is removed normally once that TTL
passes. Upgrading therefore needs no migration step and no downtime — existing entries keep
working.

`--retrieval-ttl-secs` overrides `TOKENFOLD_RETRIEVAL_TTL_SECONDS` and
`[retrieval].ttl_seconds` for new CLI originals; it does not grant consent to
store anything. Marker-backed pruning and wrap truncation still enforce
their minimum recoverable lifetime. Re-storing an existing original does not
shorten an active lease or its existing expiry.

`tokenfold retrieve gc` collects the entire configured store. Add
`--retrieval-store PATH` to select its root or `--json` for the counts. This
operation refuses retrieval settings found in an auto-discovered project
file; pass `--config PATH` if you trust that file. GC respects live leases
and the configured store-size cap. It removes expired original bytes and
retains a metadata-only expiry record for seven days after collection, so
authorized lookups still return `expired`, not `missing`, during that
window. The record carries no content or strategy metadata and consumes no
payload quota. Size eviction does not leave an expiry record.
On a case-insensitive filesystem, use the directory's exact namespace
spelling for allowlisted reads and new recoverable markers. A case alias
does not grant access to another namespace.

A **lease** is a durable promise that an entry stays retrievable until a given time, recorded
in the entry's own metadata. This is what lets a reference outlive the process that created
it: a second process running GC will not delete a leased entry, even one whose TTL has passed,
and a leased entry is still served on retrieval. Leases are released explicitly and
independently of their promised expiry, and re-acquiring one for the same holder never shortens
an existing promise.

**Stop/upgrade/resume procedure.** No action is required for existing stores. When enabling
lease-writing or quota-enforcing behavior on a shared store root:

1. Stop every process that writes to or runs GC on that root. A pre-EP-05 GC process does not
   understand leases and would delete a promised entry.
2. Upgrade all writers and GC callers to this build.
3. Resume. Entries written before the upgrade are read as version 0 and protected
   conservatively until their own TTL elapses.

A quota is a **rejection, not an eviction**: a write that would exceed it fails with
`TokenFoldError::QuotaExceeded` (exit code `5`) and nothing is written or deleted. Running GC
first, or raising the quota, is a deliberate operator decision.

`store_batch_within` checks admission and publishes under one backend lock, including across
processes. Duplicate keys in one batch count once; corrupt metadata refuses quota admission.
Re-storing identical content preserves other holders' leases and cannot shorten an existing
TTL. Entries with an unexpired finite TTL now survive size-pressure GC even without a lease;
releasing a lease does not cancel that TTL. GC can therefore remain over its requested cap,
reporting protected entries rather than breaking published references. New writes without a
finite TTL or lease remain size-evictable (legacy metadata remains conservatively protected).

`[retrieval].max_store_bytes` / `TOKENFOLD_RETRIEVAL_MAX_STORE_BYTES` now bounds
compression admission as well as GC. Python `compress(..., retrieval_max_store_bytes=...)` / `inspect(...)`
and the Rust builder expose the same limit. MCP reads the host environment only.
Rejected compression writes keep their rows inline; they do not emit unrecoverable
references or fail the entire compression. A full original receipt also consumes quota.
Preview cannot know durable occupancy and conservatively projects no drops when a quota
is configured. Upgrade all writers/GC together before relying on retention.

## Compression feature status

Run `tokenfold features status --json` to see the resolved compression feature
policy, including each transform's version, availability and reason. Status
uses the same preset, fidelity, representation and compressor controls as
`compress`. Redaction is always on. Disables win over explicit opt-ins, and
experimental, fidelity and preset restrictions cannot be overridden by an
allowlist. An unknown ID in a flag exits 2; one inherited from configuration
exits 5.

For example, `tokenfold features status --json --disable json_minify` reports
why minification is off under that policy. Match the optional `feature_digest`
in a compression receipt against the digest in feature status to identify the
policy used. This digest describes requested features and limits, not which
transforms actually ran or saved tokens. A `preset_bound` feature cannot
contribute savings under that preset. MCP reads selection controls from its
trusted host configuration and startup flags, not the working directory.
The digest does not include input bytes,
timings, credentials, paths or retrieval namespaces. Archived receipts can omit
the field.

## Proxy startup settings

The proxy accepts flags, `TOKENFOLD_PROXY_<FLAG>` environment variables, and
a trusted `[proxy]` TOML table, in that order. TOML keys use snake case
(`upstream`, `max_body_bytes`, `observation_ledger_path`); repeatable host
names use `allowed_hosts = ["localhost"]`. Use arrays for list settings and
booleans for switches. Environment names use the uppercase flag spelling,
for example `TOKENFOLD_PROXY_MAX_BODY_BYTES` or
`TOKENFOLD_PROXY_ALLOWED_HOST` (comma-separated for host names).

With `--config PATH` or `TOKENFOLD_PROXY_CONFIG`, the selected file is shared
by the host loaders. Without explicit selection, the proxy can read
`TOKENFOLD_CONFIG` or user-global settings, but not worktree-local defaults.
Upstream destinations come from trusted startup settings, never from a request.
Request-specific preset and target headers still apply only to that request
and are stripped before forwarding.

Use `X-TokenFold-Mode: passthrough` or the existing `X-TokenFold-Bypass: true`
to skip compression for a single request. On a forwarding route the body is
sent unchanged, including skipping redaction. On local `/v1/compress`, bypass
skips optional transforms and storage but still masks detected secrets. A
bypassed response reports `X-TokenFold-Skip-Reason: client_bypass` unless
another early skip reason applies, such as an encoded forwarding body.
The control headers are never sent upstream; invalid or repeated mode
headers on these routes return HTTP 400.

### Local proxy health check

Run `tokenfold-proxy --healthcheck --bind 127.0.0.1:8787` to check a running
proxy. It uses the effective `bind` setting, probes `/health` over numeric
loopback only, and exits `0` for a healthy Tokenfold proxy or `1` if the probe
fails. Wildcard binds are checked through their matching loopback address;
port `0` is not a probe target. The check has a one-second timeout, ignores
ambient HTTP proxies, and does not follow redirects or start a second proxy.
`--healthcheck` is a command-line switch, not a persistent setting. Argument
parser errors still exit `2` and configuration resolution errors still exit `5`.
An unusable effective probe address counts as a failed probe (`1`).

### Unix-socket proxy

On Unix, `tokenfold-proxy --uds <absolute-path> --upstream <url>` listens only
on the named Unix socket (mode `0600`). The path must name a file directly in
the proxy run directory, `<data-dir>/run`. The proxy can create missing private
directories. It refuses a symlink, an unsafe or unverifiable parent chain, or
an existing socket/file rather than replacing it or changing directory modes.
The run directory must belong to the proxy user with mode `0700`; on macOS
an extended ACL on the path is also grounds for refusal. Use a verified private
`TOKENFOLD_DATA_DIR` if your existing directory is unsuitable. Use the real
path, not a symlink alias, and keep it short enough for the OS socket limit.

A client can use `curl --unix-socket <absolute-path> http://localhost/health`.
Socket clients are local for token checks, but Host, Origin, framing and body
limits still apply. This mode creates no TCP discovery or reuse record. It is
not compatible with `--bind`, TCP `--healthcheck`, or launcher-owned proxy
mode, and Windows reports it as unsupported (exit `2`).

Graceful shutdown removes the socket; after an abrupt stop, confirm that no
process still owns it before removing it yourself. While the proxy runs, do not
replace the socket or its directories from another same-user or root process.

### Proxy metrics

Scrape `GET /metrics` for Prometheus text metrics. Loopback callers need no
token; remote callers must send the configured `X-TokenFold-Proxy-Token`, even
when `--allow-unauthenticated-bind` is set. The usual Host and Origin checks
still apply. Scrapes are served locally, never forwarded upstream. Unlike the
liveness endpoints, this endpoint shares the worker queue and can return 503
when the queue is full.

The metrics reset when the proxy restarts. The worker request counter and
duration histogram exclude control routes and queue wait.
`tokenfold_proxy_queue_depth` is the number of requests waiting for a
worker at scrape time. It excludes active requests and the scrape itself.
`tokenfold_proxy_queue_rejected_total` counts requests rejected because the
queue was full, including scrapes. Loopback `GET /stats` also reports these
as `process.queue_depth` and `process.queue_rejected`.

The preparation duration histogram measures local provider request work,
including observe-mode preparation. The savings histogram records the
nonnegative fraction of local input tokens saved only when exact before and
after counts and a nonzero input count are available. It excludes estimates
and observe mode, and measures preparation rather than delivery or billing.
Upstream retries do not count as new preparations. The only label is the fixed
histogram bucket bound; scraping does not read the analytics ledger.

### Local proxy rate limits

Set `--rpm 120` for requests per minute, `--tpm 50000` for estimated input
tokens per minute, or both. The same positive integers work in `[proxy]` as
`rpm` and `tpm`, or via `TOKENFOLD_PROXY_RPM` and `TOKENFOLD_PROXY_TPM`.
Both are off by default. Setting either prevents automatic proxy reuse.

Each proxy process keeps independent 60-second windows starting with the first
admitted request per credential. The key is a SHA-256 digest of the effective
upstream credential after route overrides: Authorization token, X-Api-Key,
Api-Key, X-Goog-Api-Key, or the decoded `key` or `access_token` query value.
Multiple or ambiguous credentials are rejected with 400 when limits are on.
Requests without a recognized credential share one bucket. This is not client
authentication: use a trusted gateway to restrict which credentials can be sent.

Admission charges once before compression, even if later processing fails.
TPM uses the request body as received (one token per four bytes, rounded up,
including encoded bodies), not decoded content, output tokens or billed usage.
Internal retries and local control routes do not consume additional capacity.
A refusal returns HTTP 429 with `Retry-After` in seconds. A body larger than the
entire TPM allowance must be reduced. At 4,096 active keys new credentials are
refused rather than evicting live limits. Restarting clears all windows.

### Local text price overrides

The bundled `models.toml` records `pricing_as_of` independently of the model
limits date. Override rates in the trusted user configuration directory's
`models.toml`, **not** the project config or proxy route file. For example,
these illustrative contract rates are in integer USD nanodollars per token
(1,000 equals $1 per million tokens):

```toml
[pricing."gpt-4o"]
input = 500
cached = 250
output = 1000
```

Each entry replaces the whole rate card. Supply positive `input` and `output`
and nonnegative `cached`. Anthropic entries also require `write_5m` and
`write_1h`; other providers reject them. Add a matching `[models."..."]`
profile for a new ID. Changing the provider of a bundled ID removes its
inherited prices. Unknown IDs are never priced by prefix or tokenizer.
Restart to reload. Overrides affect proxy spend accounting and explicitly
configured SDK model lookups. Routing must pass both the bundled and local
price and capacity checks; an override cannot authorize a new routing pair.

### Exact response cache

Enable `--response-cache` or `[proxy] response_cache = true` only on a trusted
loopback proxy. Off by default; incompatible with stateless and observe modes.
Repeated requests can return the **same answer, ID and usage** rather than a new
sample. A hit sets `X-TokenFold-Response-Cache: hit` and `Cache-Control: no-store`;
only the content type and body are replayed, not other provider headers.
Hits do not create another upstream charge or usage event.

The process keeps up to 64 responses in memory for reuse within 60 seconds
(expired entries are removed on lookup). Keys hash the original and forwarded
targets, ordered headers including credentials, body bytes and effective policy.
Use only where a short delay in observing credential revocation is acceptable.
Only authenticated, buffered text generation is eligible. Streaming, tools,
cookies, cache restrictions, detected secrets and payloads over 256 KiB bypass reuse.

### Cost-aware model routes

`--model-routes FILE` loads a local JSON object of exact model IDs at startup.
For example, `{"gpt-4o":"gpt-4.1"}` logs a `model_route action=advise`
message to stderr for eligible requests without changing the model. Only
add `--enforce-model-routes` if you accept different outputs. It logs
`action=enforce` and replaces the root model value before spend admission,
counting and retries. It does not change the upstream destination or auth.
The server refuses enforcement with observe mode or compression disabled.
The corresponding `[proxy]` keys are `model_routes` and `enforce_model_routes`.

Use a trusted file of at most 64 KiB. Both IDs must have bundled standard
text prices, the same provider, nondecreasing context and output limits,
no higher listed rates, and a cheaper input or output rate. No chains are
followed. Lower rates do not guarantee a lower bill or equivalent quality.

Eligible endpoints are POST `/v1/chat/completions`, `/v1/responses` and
`/v1/messages` with plain string text. Requests with tools, previous-response
links, unfamiliar options, signed bodies, explicit sessions, frozen prefixes,
idempotency keys, query parameters, content encoding, bypass, a changed
upstream path or an oversized body retain their original model. Routing
does not override independent compression and spend policies.

### Process-local spend budget

`tokenfold-proxy --budget-usd 2.50 --budget-period day --budget-estimated-basis block`
enables a spend circuit breaker shared across all credentials in this process.
It is **off by default**. The corresponding `[proxy]` keys are `budget_usd`,
`budget_period` and `budget_estimated_basis`; use a quoted decimal such as
`"2.50"` (up to six places) or a whole integer in TOML. The usual
`TOKENFOLD_PROXY_*` environment overrides apply.

Periods are fixed elapsed windows: `hour`, `day` (default), or `month`
(30 days), not calendar billing periods. Restarting the proxy resets the
window and balance. Only one priced request may be in flight, including
streaming. A competing request, exhausted budget, unsupported write route,
unpriced model, or input estimate above the remaining balance receives 429
before dispatch. Local controls, GET, HEAD and token-count routes are exempt.
Disabling compression or bypassing it does not bypass this check.

The proxy prices complete reported usage using the dated standard text rates
in `crates/tokenfold-core/models.toml` with any trusted local rate overrides.
These are estimates, not invoices.
Cache read/write accounting follows each provider; unspecified Claude write
durations use the five-minute rate. Tools, storage, non-text inputs, regional
pricing and nonstandard tiers are not covered. For missing, inconsistent or
incomplete terminal usage, including interrupted streams:

- `block` (default) refuses further priced requests until the next period.
- `count` charges estimated input plus the model output limit. Failure to price
  this estimate blocks further requests for the period.
- `ignore` makes no charge for that request. Reported usage still counts.

Loopback `/stats` exposes `spend_budget`, independent of analytics, with
nanodollar amounts as decimal strings when available. Rejected upstream
retries before the terminal attempt do not accrue separate charges. The
terminal response can exceed the remaining balance before usage is known.
Use provider-enforced billing limits for a hard ceiling across processes.

### Passive provider quota

`GET /quota` shows recent upstream rate-limit headers observed on OpenAI Chat
Completions and Responses, and Anthropic Messages requests. It is available
only to an actual loopback TCP peer, not over a Unix-domain socket or with a
remote proxy token. The usual Host and Origin checks apply. Local TCP `/stats`
also includes counts of current quota snapshots by header family; nonlocal and
Unix-socket callers do not receive that field.

The proxy observes only the final successful or 429 response, including for
streaming requests, without delaying until the body ends. Headers still reach
the caller unchanged. Snapshots are advisory: the proxy neither polls the
provider nor enforces a quota, and these values are not usage or billing data.
Missing, ambiguous or malformed fields are omitted; a reported zero is not
missing. OpenAI resets are relative milliseconds at observation time;
Anthropic resets are validated UTC timestamps. Use `age_seconds` to judge
freshness; remaining counters do not tick down locally.

Up to 64 snapshots are retained in memory for five minutes, with the oldest
evicted first. Requests without a provable credential and model scope are not
observed. Rows contain only the header family, validated quota fields, and age:
no credentials, identifiers, upstream URL, model, or payload. Nothing is saved
to disk. On a shared host, any local client admitted by the proxy can see these
rows, including those from other credentials. A reverse proxy that connects
over loopback makes its remote clients appear local; do not expose `/quota`
or local `/stats` through such a proxy to untrusted users.

### Proxy workers and upstream connection pool

The proxy defaults to twice the available CPU count, with 4–16 workers, to
allow for requests that spend most of their time waiting for upstream I/O.
Set `--workers` to override it, including `--workers 1` for constrained hosts.
The pending queue defaults to twice the effective worker count; set
`--queue-capacity` to override it.

Size one host for concurrent work, not just CPU count. As a starting estimate,
multiply the peak sustained requests per second by the mean time a worker
is occupied, including uploads and upstream streaming. For example, 4 requests
per second at 2 seconds each keep 8 workers busy on average. Leave spare
workers for bursts and control requests, then load-test with representative
payload sizes and stream durations while watching memory and CPU. Each worker
can retain a request body up to `--max-body-bytes` in addition to transform
and response buffers.

Use the queue for short bursts, not sustained overload. More queue slots
increase waiting time, not throughput. A low depth after recovery can hide
a full queue: check the increase in `tokenfold_proxy_queue_rejected_total`
and any failed scrapes as well. These limits and metrics are per process;
there is no shared queue across replicas.

The inbound listener completes one request and response at a time on each
HTTP/1.x connection. Its open-connection cap is the number of workers plus the
configured queue capacity plus 16 slots of additional headroom. An idle
connection closes after 10 seconds; an incomplete request head may receive
408 at that deadline. An admitted request can wait up to 30 seconds for a
worker and then has 60 seconds to upload its body. These limits are separate
from the compression deadline and upstream timeouts. A blocked client write
has a 30-second deadline; this does not cap an active stream's duration.

The listener handles `Expect: 100-continue` locally and does not forward it
after accepting and reading the body. A refusal with an unread upload sends the response and
closes the connection; it does not wait for the complete declared body.
On HTTP/1.1, malformed or missing `Host` can be rejected by the parser
with an empty 400; a syntactically valid but disallowed host still gets 421.

The upstream pool retains at most 10 idle connections in total and 3 per
endpoint by default. `--upstream-pool-max-idle` and
`--upstream-pool-max-idle-per-host` accept 0–256; a zero for either disables
idle reuse without limiting active exchanges. The same settings are available
under `[proxy]` as `upstream_pool_max_idle` and `upstream_pool_max_idle_per_host`,
or via `TOKENFOLD_PROXY_UPSTREAM_POOL_MAX_IDLE` and
`TOKENFOLD_PROXY_UPSTREAM_POOL_MAX_IDLE_PER_HOST`. `config show` reports the
effective values and their sources. Proxies with a nondefault pool are not
eligible for launcher reuse.

### Conversation block counts

For eligible Chat, Responses, Messages and Gemini requests, terminal proxy
events on stderr include an optional `blocks` map. Like `tokenfold simulate`,
this groups source spans by role or content type before rewriting. For example,
`"user":{"tokens":24,"exact":false}` estimates the user spans at 24 tokens.
Each span is rounded up separately at four bytes per token. Counts exclude
surrounding framing and do not add up to the whole request or billed usage.

No text or tool names appear in the map. The proxy omits it from the private
attempt log and skips it on bypass, ambiguous input, expired inspection,
requests over 128 KiB or more than 128 spans.

### Private provider attempt log

`--log-file PATH` writes one JSON line per completed provider attempt, including
retry attempts. It keeps the existing stderr output unchanged. Use a dedicated
path in a directory you control. The proxy omits model names, uses a separate
proxy-generated ID across retries, and never writes bodies, headers, upstream URLs or credentials to this
file. `config show` reports only whether it is configured and its source.

The proxy requires owner-only permissions, refuses links and foreign file
formats, and reserves `PATH.lock` for its writer lock and `PATH.1` for its one
rotated generation. Each active generation is capped at 4 MiB. The proxy writes
after responding, so an abrupt stop can lose pending attempt records. An ongoing
write failure stops diagnostic logging with a warning; it does not change the
provider response. `--stateless` cannot use the attempt log, and a proxy with
file logging is not eligible for launcher reuse.

Use `[proxy].log_file` in trusted TOML or `TOKENFOLD_PROXY_LOG_FILE` in the
environment. `TOKENFOLD_LOG` is a fallback path when the explicit environment
variable is not set. The command-line flag takes precedence over both.

### Private wire snapshots

Use `--debug-dump-dir DIR`, `[proxy].debug_dump_dir` or
`TOKENFOLD_PROXY_DEBUG_DUMP_DIR` with a dedicated existing directory (Unix:
`chmod 700`). Off by default; incompatible with stateless operation and proxy
reuse. For Claude launches use `--wire-debug DIR`.

For dispatched provider JSON requests, each owner-only `NNN.wire.json` records
an opaque request ID and the before/after request sizes and structural shapes.
Only known field names survive. Other keys become positional labels; string
values become byte lengths, and numbers and booleans become type names.
No headers, literal prompt text or responses are captured. Treat sizes and
structure as sensitive. Encoded, bypassed, count-only, ambiguous or oversized
requests are skipped. Each side is limited to 256 KiB and 512 JSON nodes.
At most 64 snapshots of up to 64 KiB each are written across restarts. Files
are never overwritten; use a fresh directory to resume after the limit.

### Opt-in compression receipts

Use `--receipts-dir PATH`, `[proxy].receipts_dir`, or
`TOKENFOLD_PROXY_RECEIPTS_DIR` to store metadata-only receipts in an existing,
dedicated directory that other users cannot write. A successful local
compression or a forwarded request with an applied rewrite and an upstream
response can carry an opaque
`X-TokenFold-Receipt-Id` header. Look for `<id>.receipt.json`; when the attempt
log is enabled, a forwarded request uses that same ID there. Caller-supplied
request IDs are not used as filenames. Forwarding in observe mode and provider
token-count requests do not create receipts; explicit local calls still do.

To read one receipt without opening a ledger or contacting the proxy:

```sh
tokenfold inspect --request-id 0123456789abcdef --receipts-dir /private/receipts
```

Use the 16 lowercase hexadecimal characters from the receipt header, not the
caller request ID. Omit `--receipts-dir` to use the configured proxy directory.
The command reads a single private regular file, checks its canonical schema,
matching ID and token savings, and prints JSON. Saved tokens must equal the
original count minus the compressed count, floored at zero. This is not a cryptographic signature:
use a trusted directory. Missing, expired or invalid files fail without
printing their contents. Do not mix this lookup with preview flags.

For changed, non-redacted compression with persisted retrieval markers,
`diff` describes one replacement span: unchanged prefix and suffix lengths,
removed and inserted byte counts, and total original bytes stored. The span
covers all edits between the first and last change. For local compression
it compares the content string or compact messages arrays; for forwarding
it compares the request bodies. These are byte offsets, not text snippets.
No stored content is read, and a historical receipt does not guarantee
the original still exists.

Files contain compression status, available token counts, budget and retrieval
metadata, and the policy digest sent in `X-TokenFold-Feature-Digest`. Older files
without the digest remain readable. Files do not contain request or response
bodies, tool names, paths, original content, or credentials. The proxy writes owner-only files
after responding; a stopped process or file error can leave a header without
a saved receipt. It keeps the latest 256 receipts and reserves the
`.tokenfold-receipts.lock` and `.tokenfold-receipt.pending` names for its use.
If an interrupted write leaves an unreadable pending file, startup refuses
the directory rather than deleting a file it cannot verify.
Stateless proxies cannot write receipts; proxies configured to write them are
not eligible for launcher reuse.

### Upstream timeouts

`--upstream-timeout-secs` caps the whole upstream exchange, including response
streaming. The default is 300 seconds for standalone proxies and Codex, and 660
seconds for a proxy started by `tokenfold launch claude`. An explicit setting
still wins. Further optional phase limits can expire first:

| Flag | Phase |
| --- | --- |
| `--connect-timeout-secs` | Establish the upstream socket, including the TLS handshake. |
| `--response-timeout-secs` | Receive the complete response headers. |
| `--stream-timeout-secs` | Receive the response body, buffered or streamed. This is a total body deadline, not an idle timeout. |

Each accepts 1–86400 seconds and the standard proxy env and TOML spellings.
A timeout before response delivery returns HTTP 504. A timeout after streaming
has begun ends the stream and records a timed-out attempt without rewriting
its status. Automatic launcher reuse requires the matching default exchange
cap and no custom phase limits. To offer a standalone proxy for Claude reuse,
configure `--client-usage uncompressed --upstream-timeout-secs 660` and leave
the other reuse settings at their defaults.

### Upstream retries

The proxy does not retry by default. Set `--retry-max-attempts N` (0–3 extra
attempts) in trusted startup configuration to retry HTTP 429, HTTP 529 or a
temporary failure while establishing the upstream connection. The proxy
resends the same admitted bytes to the same destination. Transport failures
after sending the request, including read errors and stalls in a started
response body, are not retried.

The proxy honors both forms of [`Retry-After`](https://www.rfc-editor.org/rfc/rfc9110.html#name-retry-after):
delay seconds and an HTTP date. The whole-exchange deadline includes the wait
and all attempts. Invalid or repeated hints, waits over 30 seconds, or waits
that will not fit the remaining deadline leave the original upstream response
intact. Without a hint (or after a connection failure), the proxy waits
100 milliseconds before retrying. Enabling retries prevents automatic reuse on
both sides: a retry-enabled proxy isn't offered, and a retry-enabled launch
won't borrow a default proxy.

Measurement events share the request ID and number each actual attempt
starting at 1. An intermediate refusal body that the proxy discards cannot
report usage. The analytics ledger keeps one row per client request.

### Local proxy discovery

Once bound, the native proxy publishes its actual socket in
`run/proxy-<port>.json` under the Tokenfold data root. Set
`TOKENFOLD_DATA_DIR` to an absolute path to choose that root. The proxy holds
the port's lock until it exits. The record and `/health` share the
service identity, version, preset, process and instance IDs, and a hash
of the parsed upstream base URL. The hash includes the mount path without
publishing it in the registry. Treat the record as a discovery hint, not
proof that the process is still running.

`--idle-exit-secs N` stops the proxy after that many seconds with no active
or queued requests. Health and readiness polling do not reset the timer.
Active requests, including streaming responses, can finish before the
timer starts. A normal exit removes the run record; after a forced exit,
the next lock owner can replace a stale record. The lock filename can
remain even when no process holds it.

`--stateless` skips the run file and analytics ledger and uses in-memory
retrieval and observation state. It cannot be combined with a persistent
store, an observation ledger path, an observation cache directory, or reversible forwarding. Use it when
there is no writable absolute data root or the proxy must not publish state.

### Unmodified provider bodies

`--no-compress` skips the compression pipeline, **including its body
redaction**. Only use it with an upstream trusted to receive the original
input. Neither a loopback listener nor `--stateless` prevents the upstream
from receiving that input.

### Single-prompt agent routing

Run `tokenfold launch <agent> --dry-run` before a real prompt. These
version-checked targets start their own loopback proxy and use temporary
profiles that are removed on normal exit. Each invocation takes one prompt
after `--`. A profile does not isolate the working directory or prevent
native tools from contacting other services.

- **Grok Build 1.0.112**: `tokenfold launch grok -- -p "Explain this project"`
  routes the xAI client and model discovery to the proxy, with
  `https://api.x.ai` upstream. Set `XAI_API_KEY`. To register the stdio
  server in a project separately, use `tokenfold init --agent grok-build`,
  verify with `grok mcp list --json` and remove it with
  `tokenfold uninit --agent grok-build`.
- **Droid 1.33.0**: `tokenfold launch droid -- "Explain this project"`
  selects a temporary custom model. Factory requires its own
  `FACTORY_API_KEY` in addition to the model provider key. The launcher
  requests no telemetry or cloud sync; organization policy can refuse
  these flags. Factory service calls are separate from model routing.
- **Hermes Agent 0.19.0**: `tokenfold launch hermes --mcp -- -q "Explain this project"`
  uses one proxy per launch and upstream. Install the matching Hermes MCP
  extra to expose the authenticated retrieval tool. Registration is
  temporary and does not enable original storage or reversible compression.
  Safe mode and ignored user configuration are incompatible with this route.

Droid and Hermes use `OPENAI_API_KEY` for `https://api.openai.com`.
An explicit custom HTTPS origin requires `TOKENFOLD_DROID_API_KEY` or
`TOKENFOLD_HERMES_API_KEY`, respectively. Specify only the origin, without
a path, credentials, query or fragment. Grok and Hermes also accept numeric
loopback HTTP test origins; use only synthetic keys there. Droid requires
HTTPS even for tests.

### Codex ChatGPT Responses preset

This experimental proxy preset is separate from `tokenfold launch codex`,
which still requires an API key. It accepts only the ChatGPT Responses
model route, not sign-in, account management, plugins or general web traffic.
Codex handles its own authentication; Tokenfold does not acquire or refresh
credentials. The local proxy sees the bearer, account ID and request body.
Use a trusted machine and verify the listener before routing any credentials.

```sh
tokenfold-proxy --bind 127.0.0.1:8787 --upstream https://chatgpt.com \
  --upstream-provider codex-chatgpt --stateless --no-env-proxy --client-usage provider
```

The named **Codex CLI 0.147.0** test uses a synthetic account on an isolated
network. It sets the built-in provider's `openai_base_url` to the listener
plus `/backend-api/codex` and disables `features.enable_request_compression`.
The client falls back from WebSocket (426) to HTTP streaming. Only plain JSON
`POST /backend-api/codex/responses` with one bearer and account identifier
is admitted for forwarding. Compressed bodies, cookie credentials, alternate
routes, client overrides and retries are refused. The preset cannot be a
per-prefix provider label. Numeric loopback HTTP upstreams are for isolated
tests with synthetic credentials only. Live subscription use is unverified.

### Copilot CLI BYOK

For native GitHub Copilot CLI **1.0.110** only, set
`COPILOT_PROVIDER_API_KEY` in the parent environment using your secret
manager. Use an OpenAI key, not a GitHub subscription token. Preview first:

```sh
tokenfold launch copilot --dry-run --model gpt-4o-mini
tokenfold launch copilot --model gpt-4o-mini -- -p "Explain this project"
```

The launcher checks the executable version and runs one prompt with a fresh
temporary Copilot home. It sets `COPILOT_OFFLINE=true` and routes the
[OpenAI-compatible provider](https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-llm-models)
to a private loopback proxy. Offline means no Copilot subscription is needed,
**not** that the provider request stays local. The upstream is
`https://api.openai.com` or an explicit numeric loopback HTTP test origin.
The model defaults to `gpt-4o-mini`. Use only trusted projects, executables
and tools: this is not a sandbox.

This managed preset is stateless and never joins another proxy. It accepts
only Chat Completions at `POST /v1/chat/completions` with the matching
bearer key. It refuses malformed or encoded JSON, duplicate keys, detected
secrets, request overrides and bodies above the inspection limit. Detection
is not exhaustive: accepted bodies are forwarded **without redaction or
compression**, and usage is the provider's. Do not send confidential content.
The launcher does not accept extra native flags, interactive sign-in,
subscription routing, MCP registration or wire dumps.

### Observe mode

Run `tokenfold-proxy --upstream https://api.openai.com --observe` to see what
compression might save before enabling rewrites. Set the same mode with
`TOKENFOLD_PROXY_OBSERVE=true` or `observe = true` in trusted `[proxy]` settings.
Do not combine it with `--no-compress`, which skips the compression pass entirely.

Observe mode always sends admitted provider request bodies **byte for byte**.
That also means it **does not redact the forwarded body**; use it only with
an upstream that is already trusted to receive the original input. It does
not change local `/v1/compress`, upload limits, or provider response bodies. It
does not retain originals or update observation sessions. Encoded, oversized,
client-bypassed, malformed, or unmeasurable requests do not get projections.

Look for `"status":"observed"` in the proxy's terminal measurement log and
in `recent_requests` from `GET /stats` when analytics is enabled.
`projected_saved_tokens`, when present, is an estimate from the dry run,
not a reduction in billed or transmitted tokens. The run records zero actual
savings in the ledger and does not alter provider usage. The provider unit
adapter projects a byte-based estimate without using session history.

### Claude client usage

`tokenfold-proxy --client-usage provider` (the default) leaves the provider's
response usage unchanged. Opt into `--client-usage uncompressed` to help
Claude Code compact when it would have without the proxy. The equivalent trusted
settings are `TOKENFOLD_PROXY_CLIENT_USAGE=uncompressed` and
`client_usage = "uncompressed"` in `[proxy]`.
`tokenfold launch claude` selects this mode and reports it in `--dry-run`.

After compressing an Anthropic Messages request, Tokenfold adds its estimated
savings to client-facing `input_tokens` in buffered JSON or in eligible
`message_start` and cumulative `message_delta` events over HTTP/1.1. Tokenfold
does not change cache counters, output tokens, provider measurement, or the ledger.
`X-TokenFold-Client-Usage: uncompressed-estimate` indicates the projection for
JSON or that it is enabled for an SSE response; it is not a billing figure or
guarantee that the estimate matches Claude's tokenizer. Observe mode, upstream
errors, encoded responses, and integrity-protected responses are not rewritten.

### Anthropic context-limit warnings

On a successful Messages request with an estimated forwarded input of at least
90% of its known context window, the proxy adds
`X-TokenFold-Context-Warning: estimated-input=N; limit=M; source=provider`
(or `source=registry`). The input count is a byte-based estimate of the whole
request, including any cached prefix. The warning never rejects or shrinks a
request, and it does not add `max_tokens` to the input estimate.

The proxy remembers numeric context-overflow errors for up to 30 minutes,
scoped to the upstream URL, model, credentials, and protocol/beta headers.
Otherwise it uses the trusted model table when available. `Anthropic-Beta`
is forwarded unchanged and uses a separate learned scope; the
`context-1m-2025-08-07` header alone does not assume a million-token limit.
Learning is in-memory only and does not log provider error text.
This advisory inspects admitted JSON requests up to 8 MiB (independent of the
compression cap) and error responses up to 16 KiB.

### Trusted upstream routing

`--upstream` remains required and handles forwarding requests with no matching
route. Add repeatable `--route PREFIX=URL[,name=N][,provider=LABEL]` settings to select other
upstreams by path:

```sh
tokenfold-proxy --upstream https://api.openai.com \
  --route '/v1/messages=https://api.anthropic.com,name=anthropic'
```

The longest whole-segment prefix wins: `/v1/messages` matches itself and
`/v1/messages/batches`, not `/v1/messages-extra`. Matching is case-sensitive,
does not decode escaped separators, and ignores the query. Trailing slashes in
configured prefixes do not change the match. `/` matches every forwarding path.
The proxy appends the **entire incoming path and query** to the selected base URL.
Local control endpoints always stay local, and provider errors do not fall back
to the default.

Every destination follows the same validation as `--upstream` (no credentials,
query, or fragment; non-loopback HTTP requires `--insecure-upstream`). A literal comma in a
base URL path must be encoded as `%2C`. Prefixes and optional names must be
unique; names use ASCII letters, digits, hyphens, or underscores.
Only route count and source appear in
`config show`. The other trusted sources are newline-separated
`TOKENFOLD_PROXY_ROUTE` and the `routes` array under the `[proxy]` TOML table.
Each higher-priority source replaces the entire route list.

Clients can select a named route with `X-TokenFold-Upstream: anthropic`.
To also allow origin selectors, configure repeatable
`--allow-client-upstream https://api.example.com`. The trusted TOML setting is
`[proxy].allow_client_upstream` (an array of origins); the corresponding
`TOKENFOLD_PROXY_ALLOW_CLIENT_UPSTREAM` is comma-separated.

An allowed origin matches by scheme, literal host (case-insensitive), and
effective port. It cannot include credentials, a path beyond `/`, a query,
or a fragment. The proxy always connects to the configured destination;
the client's selector is never forwarded, used as a connection URL, or
echoed. With client selection configured, unknown or repeated selectors give
HTTP 400 before forwarding. Without any named routes or allowlisted origins,
the header is ignored and stripped as before. Explicit forwarding-session
pins are isolated by the selected base URL when this feature is enabled.

### Azure OpenAI and Microsoft Foundry

Point the client at the loopback proxy, but keep its original provider request
path, query and authentication headers. Configure trusted HTTPS **origins** as
destinations. Do not append `/openai`, `/api/projects/...` or `/anthropic` to
these origins: the proxy appends the whole incoming target.

```sh
tokenfold-proxy --bind 127.0.0.1:8787 --upstream "$DEFAULT_UPSTREAM" \
  --route "/openai/deployments=$AZURE_OPENAI_ORIGIN" \
  --route "/api/projects=$FOUNDRY_ORIGIN" \
  --route "/anthropic=$FOUNDRY_ORIGIN"
```

Set `AZURE_OPENAI_ORIGIN` to your Azure resource origin, such as
`https://<resource>.openai.azure.com`, and `FOUNDRY_ORIGIN` to
`https://<resource>.services.ai.azure.com`. Set `DEFAULT_UPSTREAM` to the
trusted destination for other paths, or to `https://unmatched.invalid` when
you intend unmatched requests to fail.

| Request | Path sent to the loopback proxy | Example client authentication |
| --- | --- | --- |
| [Azure deployment Chat](https://learn.microsoft.com/azure/foundry/agents/how-to/ai-gateway) | `/openai/deployments/<deployment>/chat/completions?api-version=2024-10-21` | `api-key` |
| [Foundry project Responses](https://learn.microsoft.com/rest/api/microsoft-foundry/aiproject) | `/api/projects/<project>/openai/v1/responses` | `Authorization: Bearer …` |
| [Foundry resource Claude Messages](https://learn.microsoft.com/azure/foundry/foundry-models/how-to/use-foundry-models-claude) | `/anthropic/v1/messages` | `x-api-key` where the deployment supports it; keep `anthropic-version` |

The proxy doesn't obtain or refresh service credentials. Don't put them in the
URL. The POST path selects the existing Chat, Responses, or Messages adapter;
a matching path does not override normal compression policy. These examples
were checked with synthetic HTTPS origins, not with live Azure credentials or
deployments. Check the service documentation for the authentication and model
supported by your deployment.

### Local OpenAI-compatible servers

Use a numeric loopback address (`127.0.0.1` or `[::1]`) for plaintext upstreams
on the same machine. Without `--insecure-upstream`, these connections always
go directly to loopback, even when other upstreams use an outbound proxy.
Hostnames, including `localhost`, do not qualify for this exception.

For a server already running on your machine, choose the corresponding
Tokenfold command and point the OpenAI-compatible client at
`http://127.0.0.1:8765/v1`. Do not append `/v1` to the upstream URL: the client
already sends `/v1/chat/completions` or `/v1/models`.

| Backend | Example Tokenfold command (adjust the upstream port if needed) |
| --- | --- |
| [Ollama](https://github.com/ollama/ollama/blob/main/docs/api/openai-compatibility.mdx) | `tokenfold-proxy --bind 127.0.0.1:8765 --upstream http://127.0.0.1:11434 --upstream-provider ollama` |
| [vLLM](https://docs.vllm.ai/en/stable/getting_started/quickstart/) | `tokenfold-proxy --bind 127.0.0.1:8765 --upstream http://127.0.0.1:8000 --upstream-provider vllm` |
| [llama.cpp](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md) | `tokenfold-proxy --bind 127.0.0.1:8765 --upstream http://127.0.0.1:9931 --upstream-provider llama.cpp` |

These local backend labels only appear as `provider_label` in forwarding
measurements; they do not change protocol detection or infer token usage. Use
`--upstream-provider openai-compatible` for another compatible backend, or set
the default label in `[proxy].upstream_provider` or `TOKENFOLD_PROXY_UPSTREAM_PROVIDER`.
For a named route, set `provider=LABEL` in the route entry. An exact-origin
selector does not inherit a label even if it matches the same origin.
The proxy tests the shared wire contract against loopback fixtures; supported
model features still depend on the backend and model you run.

For a translating gateway, see [Run Tokenfold in front of LiteLLM](integrations/litellm.md).

### Operator-supplied route headers

Set `--route-header Authorization=ENV:PROVIDER_AUTH` for the default upstream.
For a route configured with `name=anthropic`, set
`--route-header anthropic:X-Api-Key=ENV:ANTHROPIC_API_KEY` instead. Repeat the
flag for additional fields. Trusted configuration can also use a
`[proxy].route_headers` array or comma-separated `TOKENFOLD_PROXY_ROUTE_HEADER`.
As with routes, a higher-priority source replaces the whole list.

The proxy reads the values from its own environment at startup and replaces all
client copies of the configured fields, ignoring header-name case. A named
route gets its own headers whether selected by path or by name. An allowlisted
origin selected by URL does not inherit those headers, even at the same origin.
Missing or invalid values, duplicate fields on one route, and transport,
framing, or proxy-control fields are rejected at startup. `config show` lists
only the count and source. Restart the proxy to rotate a value; the route will
not reuse replay state or learned limits from its previous headers.

Use HTTPS for credential-bearing upstreams. Admitted forwarding clients can
use the configured credentials on routes they can select or reach by path;
do not expose those routes to clients you do not trust.
The proxy forwards upstream responses rather than screening them for credentials,
so use only trusted upstreams that do not echo secret request headers.
`tokenfold launch` shares its environment with the launched client; run the
proxy separately if that client process must not have access to the variables.

### Outbound corporate proxy

Set `--http-proxy https://proxy.example.com:8443`,
`TOKENFOLD_PROXY_HTTP_PROXY`, or `http_proxy` under `[proxy]` to use an
HTTP(S) CONNECT proxy for outbound provider requests. Local control endpoints
and plaintext numeric-loopback upstreams admitted without `--insecure-upstream`
never use it. An explicit proxy overrides the ambient proxy and its bypass
list. Use a trusted environment or config file for proxy credentials rather
than putting them on the command line. Use HTTPS to protect proxy credentials
in transit; Tokenfold does not include the proxy URL in `config show` or errors.

With no explicit proxy, the default honors `ALL_PROXY`, `HTTPS_PROXY`,
`HTTP_PROXY` and their lowercase variants, plus `NO_PROXY`. A numeric-loopback
default without path routes stays direct when no explicit proxy is configured,
even if other origins are allowlisted. Use
`--no-env-proxy`, `TOKENFOLD_PROXY_NO_ENV_PROXY=true`, or `no_env_proxy = true`
under `[proxy]` to ignore ambient settings. This does not disable a proxy
configured explicitly. Launcher-owned plaintext upstreams must be direct
numeric loopback, and the launcher will not borrow a proxy with custom egress.
Explicit proxy URLs support simple Basic credentials in userinfo; percent
escapes there are rejected rather than sent as literal password characters.
CONNECT setup is checked against the connect deadline, including HTTPS gateway
TLS. HTTPS providers still require a separate, verified origin TLS handshake.

### Upstream TLS trust

HTTPS uses the bundled Mozilla roots plus the operating system's trusted roots:
the Windows certificate store, the macOS keychain, or the system CA bundle on
Linux. The system loader honors `SSL_CERT_FILE` and `SSL_CERT_DIR` as overrides
for the **system** source; the bundled roots still apply.

For a private CA, set `--ca-bundle PATH`, `TOKENFOLD_PROXY_CA_BUNDLE`, or
`ca_bundle` in the trusted `[proxy]` table. The file must contain one or more
valid PEM CA certificates, not private keys. That bundle adds trust for
**all** configured upstreams and any HTTPS CONNECT proxy; it does not replace
the other roots or disable hostname verification. An unreadable or invalid
explicit bundle stops startup.
The proxy reads trust roots at startup; restart after changing them.
An explicit CA bundle, or either `SSL_CERT_FILE` or `SSL_CERT_DIR` being set,
disables automatic launcher reuse on both sides, even if the value is empty.
`tokenfold config show` reports only whether the bundle is configured and its
source. `--insecure-upstream` permits explicitly configured HTTP destinations
but does not weaken HTTPS checks.

### Forwarding size limits

`--max-body-bytes` is the admission limit (100 MiB by default). The proxy
rejects requests above it with HTTP 413. A custom admission or compression
inspection limit disables automatic launcher reuse, so a launch cannot silently
inherit different limits from a running proxy.

`--max-compress-bytes` limits inspection and compression of admitted requests.
The default is 256 KiB (262,144 bytes), except when `tokenfold launch claude`
(standard, not cloud) or `tokenfold launch codex` starts its own proxy. Those
proxies default to 1 MiB (1,048,576 bytes). Explicit environment or config
limits still win. Joining an existing proxy or service never changes its limit.

The larger limit keeps longer conversations eligible for compression but can
increase local processing time and memory use. Crossing the limit can break a
previously compressed prompt prefix and reduce provider cache reuse.
Over the limit, the proxy sends the body byte-for-byte
unchanged, without compression-path parsing, redaction, or local storage.
The independently bounded context advisory can still inspect Anthropic
Messages. The proxy returns the
upstream response with `X-TokenFold-Skip-Reason: oversized`, unless another
passthrough reason applies. A body exactly at the cap is still eligible for
compression. Eligibility does not guarantee a rewrite. For example, when
checking provider tool results without a deadline, Tokenfold declines a BPE
count containing a run of more than 8,192 ASCII letters, punctuation bytes,
or whitespace bytes of the same class. It keeps
the verified baseline rather than trimming the input or guessing token savings.

Set the cap to `0` to skip inspection of all nonempty forwarding
bodies. The cap does not change local `/v1/compress` or retrieval.

Configure it with the flag, `TOKENFOLD_PROXY_MAX_COMPRESS_BYTES`, or
`[proxy].max_compress_bytes`. The local Windows release-build pilot used one
worker and synthetic tool schemas over loopback. At 256 KiB, its observed p95
was 145–170 ms in two short runs, versus 229–243 ms at 512 KiB. This informed
the standalone default, not a hosted latency or allocation guarantee. Reproduce the
uncapped schema pilot (token cache mode and envelope minification, not the default stable policy) with `python eval/research/measure_proxy_compression_cap.py
<proxy-binary> --cap 104857600`.

Run `tokenfold config show` (optionally with `--config PATH`) for a JSON
snapshot of local CLI settings and trusted proxy startup settings, including
their policy and analytics settings. Values are labeled by source: flag,
environment, config file, or default. The effective local compressor deny
list can combine sources. Paths, namespaces, URLs and host lists are shown
as presence or counts rather than raw values.

`--preset`, `--target-tokens` and `--format` preview local CLI options.
`--request-preset` and `--request-target-tokens` instead preview the
corresponding proxy request headers in `proxy_request`:

```sh
tokenfold config show --target-tokens 1000 --request-preset conservative --request-target-tokens 800
```

The snapshot does not read a payload, make a request, inspect a running
daemon's flags, or authorize storage or a transform. Command-specific safety
checks still apply when the actual command runs.

### Proxy retention

The proxy uses one store for publication, lookup and cleanup. The
`memory` backend lasts only as long as that proxy process; reversible
pruning still requires a durable filesystem store.
Choose the backend and root with `--retrieval-backend` and
`--retrieval-store-path`. Their `TOKENFOLD_PROXY_*` environment twins
override the corresponding `TOKENFOLD_RETRIEVAL_BACKEND` /
`TOKENFOLD_RETRIEVAL_STORE_PATH` aliases. In trusted config, the corresponding
`[proxy]` keys beat the shared `[retrieval].backend` /
`[retrieval].store_path` defaults. Implicit global config discovery requires an
absolute config root. An implicit filesystem store requires an absolute data root;
otherwise pass `--retrieval-store-path`.

The proxy accepts `--retrieval-ttl-secs` and `--retrieval-max-store-bytes`.
Shared `TOKENFOLD_RETRIEVAL_TTL_SECONDS`, `TOKENFOLD_RETRIEVAL_MAX_STORE_BYTES`,
`[retrieval].ttl_seconds`, and `[retrieval].max_store_bytes` remain supported
as fallbacks in their environment or file layers. Clients cannot override
TTL or quota.

Background GC runs outside request handlers every hour by default. Set
`--retrieval-gc-interval-secs` or its corresponding `TOKENFOLD_PROXY_*` or
`[proxy]` setting. `TOKENFOLD_RETRIEVAL_GC_INTERVAL_SECS` and
`[retrieval].gc_interval_secs` remain supported fallbacks;
`0` disables it. Each scheduled attempt skips a busy store instead of
waiting for its lock. Failed cleanup leaves the proxy serving requests and
is retried at the next interval.

### Filter a referenced original

Use `tokenfold retrieve <hash-or-marker> --query "parser EOF"`,
`GET /v1/retrieve/<hash>?query=parser+EOF`, or a `query` string in the JSON
body of `POST /v1/retrieve`. The MCP `tokenfold_retrieve` tool accepts the
same filter alongside a `hash` or `marker`.

A case-insensitive whole-word match on any query term returns the complete
original; a nonmatch returns the usual missing result, with no content.
Queries must contain a word and fit in 4096 UTF-8 bytes. Authorization,
expiry and restore-size checks still apply before matching. This filter
never searches other entries or returns snippets.

### Retrieval activity

`GET /v1/retrieve/stats` and unfiltered `GET /stats` report the proxy's
in-memory `retrieval.hits`, `retrieval.misses` and `retrieval.expired`.
Unfiltered MCP `tokenfold_stats` reports the same counters for that stdio
session; HTTP MCP shares the proxy counters. Each explicit lookup counts once after query filtering. Invalid
requests, namespace denials, byte-limit refusals and corpus discovery are
not counted. No query text, hashes or original content are stored by these
counters. They start at zero on restart and are not included in scoped or
windowed ledger queries.

### Host-published MCP evidence search

Without a hash or marker, `tokenfold_retrieve` accepts `query`,
`namespace` and `top_k` (default 5, maximum 20) for ranked search.
Search is opt-in: set `TOKENFOLD_RETRIEVAL_SEARCH_MANIFEST` to a host-owned JSON file:

```json
{"version":1,"namespaces":{"default":["<bare SHA-256 hash>"]}}
```

The caller cannot choose that path or enumerate the store. The host publishes only hashes
it authorizes for discovery. Existing namespace authorization also applies. The file is
limited to 64 KiB and 512 hashes per namespace; each indexable entry to 16 KiB; the index
to 1 MiB; the query to 4096 bytes. The index is rebuilt for each query and live entries are
rechecked for deletion/expiry. Duplicate hashes count once.

Responses contain whole entries (`hash`, `namespace`, `content`, `score`), never incomplete
rows. Total returned content is capped by `TOKENFOLD_RETRIEVAL_MAX_RESTORE_BYTES` and an
absolute 64 KiB ceiling. Oversized hits are omitted with `over_budget`; no matches give
`no_match`. These are per-call content limits, not a cumulative session token budget.
Exact-hash retrieval remains available separately. Neither path re-executes a tool.


### Provider observation routes

The proxy identifies supported JSON `POST` routes using the path suffix:

| Suffix | Adapter |
| --- | --- |
| `/chat/completions` | OpenAI Chat Completions |
| `/v1/messages` | Anthropic Messages |
| `/v1/responses`, `/backend-api/codex/responses` | OpenAI Responses |

An upstream prefix can precede the suffix. Query parameters and request-body
fields do not select a provider; the requested model is resolved within the
selected provider. In the default `--cache-mode stable`, the adapter rewrites
only eligible units and leaves the surrounding JSON untouched. Recognized
sessions pin their first accepted lossless policy. Unit rewrites report a
local byte-based estimate, not an exact provider token count. Unrelated routes
and look-alike paths do not enable optional compression. Mandatory masking
remains separate from route selection.

For recurring agent tasks, see [how to keep the prompt layout stable](cache-layout.md).

On Responses routes, eligible text in function and custom tool outputs can be
compressed. The adapter preserves call IDs, tool inputs, item order, non-text
parts and `previous_response_id`. Incomplete or mismatched visible call batches
are kept unchanged.

For a matched Codex `exec_command` call, the Responses adapter can also
minify a complete JSON object or array after a successful exit. It preserves
the command header, original token count and final line ending. Running
sessions and failed commands do not qualify for this optimization.

A wrapped Codex MCP result can be minified when it
matches an MCP function call visible in the request. Only the JSON inside
its text blocks changes. By default this removes only JSON whitespace.
With the explicit lossless recipe
`--representation folded --compressors mixed_sections,log_field_fold,json_minify,json_field_fold`,
eligible rows in either successful command output or MCP text can also be
folded if decoding restores the ordered minified JSON.
Timing, framing, non-text blocks and other fields stay intact. No retrieval
references are published inside these frames. For recovery, pass just the
JSON command body or the unescaped MCP text value to `tokenfold decode --from json -`.
Decoding the entire Responses request does not expand these inner folds.

For repeated JSON records, append `json_fixed_columns` to the four compressors
above to store constant scalar fields once. This requires lossless folded
output. In `__tf_shapes__`, `all_rows_v1` names the constants and `positions`
gives their zero-based positions in the same order. Each row contains only
the varying cells. Preserve key order and use a matching decoder. Older
versions may reject the frame or return it unchanged.

This is an experimental layout for consumers that decode before reading.
Models reading folded rows directly can misidentify fields even when the
decoder restores every value. Omit this ID to retain the prior layout.

By default, Responses WebSocket upgrades receive a local `426` after admission
so compatible clients retry over HTTP/SSE. For a trusted non-browser client,
run `tokenfold-proxy --upstream https://api.openai.com --websocket-relay`.
**Frames pass through unchanged, without redaction, compression, retrieval or
token accounting.** Use HTTP/SSE when those protections are required.

This command-line opt-in requires a standalone local listener and one direct
HTTPS upstream (numeric loopback HTTP is allowed for tests). It refuses outbound
proxies, route overrides, model routing, output steering, budgets, rate limits,
receipts and phase timeouts. The proxy rejects Origin headers, strips internal
headers and extension offers, and verifies the upstream handshake before switching.
Each connection occupies one worker. The handshake has a 10-second ceiling;
`--upstream-timeout-secs` bounds the entire exchange including the handshake.
Only the sanitized HTTP upgrade outcome is logged, not frame contents.

**Experimental, lossy tool schemas.** For Chat Completions, Responses or
Anthropic Messages, start the proxy with `--cache-mode token --tool-schema compact`.
This command-line opt-in removes schema annotations (`title`, `examples`,
`$comment`) and eligible standard root `$schema` declarations from tool input
schemas. Examples and dialect selection can affect model behavior. Tool names,
descriptions, property names, defaults and validation constraints are retained.
Referenced, signed or cache-protected payloads can skip the rewrite. Do not
use with signed requests. The flag conflicts with explicit fidelity settings,
frozen prefixes, whole-envelope minification and disabled compression.

Use `--observe` first to project savings without forwarding the rewrite.
An applied rewrite adds `tool_schema_compaction` to `X-TokenFold-Applied`;
when private receipts are enabled the request is labeled `lossy`. Counts
are estimates, not a guarantee of lower provider billing.

`--cache-mode token` uses the current unit policy without reading or writing
stable forwarding commitments. For the previous whole-envelope minifier on
Chat Completions and Messages, use `--cache-mode token --envelope-minify`.
Responses still uses its unit adapter. The old `--observations` switch is
accepted but no longer required. Whole-envelope minification cannot be combined
with that switch, reversible fidelity or a frozen prefix. Successful unit rewrites return
`X-TokenFold-Status: compressed`, `X-TokenFold-Applied: observation` and
the usual original/compressed token and savings percentage headers.
`X-TokenFold-Estimator: heuristic` means the counts estimate the entire
request before and after forwarding preparation, not provider billing.
A unit decision that keeps the baseline reports `passthrough` with an
`X-TokenFold-Skip-Reason` instead of savings. Observe-only projections,
count requests and upstream errors do not receive these unit headers.

To
retain an entire forwarded Chat or Messages request with
`X-TokenFold-Store-Originals: true`, use the explicit envelope mode. Lossless
unit mode does not store whole requests; reversible forwarding can store
selected originals only under its separate consent rules.

A best-effort token target applies to the whole provider request, not each tool
result. A new stable session can leave eligible results inline when it already
meets its target, recording only fingerprints. After that, the stable session
prioritizes the pinned representation over the soft target, even if a later
turn becomes shorter. Previously sent inline results stay inline; new results
can still compress.

Set the same options with `cache_mode` and `envelope_minify` in trusted
`[proxy]` settings, or use `TOKENFOLD_PROXY_CACHE_MODE` and
`TOKENFOLD_PROXY_ENVELOPE_MINIFY`.

#### Recompression result cache

Stable sessions can reuse a previously verified lossless tool-result edit.
The cache is scoped to the session, exact input unit, compressor policy and
versions, and estimator. A hit still has to pass the round-trip check and the
current envelope budget. It does not replay requests or reuse reversible
retrieval references. Preview calls do not read or write this cache.

The in-memory cache holds up to 64 results for at most five minutes or the
configured session TTL, whichever is shorter. The input and result must each
fit within 16 KiB. For restart reuse, set `--observation-cache-dir` (trusted
`[proxy].observation_cache_dir`, or `TOKENFOLD_PROXY_OBSERVATION_CACHE_DIR`) to a
dedicated private directory. The disk snapshot contains compressed tool-result
text, not entire requests; it can still contain sensitive data. Recognized
secrets are excluded. Timed requests perform no cache file I/O. Expired entries
cannot be reused, but expiration is not secure erasure of an old snapshot.

### Gemini native forwarding

For a trusted Gemini upstream, use `--upstream-provider gemini` for the
default upstream or `provider=gemini` in the operator's `--route` entry.
The request and upstream paths must both be native
`POST /v1beta/models/<model>:generateContent` or `:streamGenerateContent`
paths. Vertex express API-key requests also support the same operations under
`/v1beta1/publishers/google/models/<model>` with the Gemini label.
A matching path alone never enables rewriting. For project-scoped Vertex AI, use a
[separate, project- and location-bound route](vertex.md).

With `--cache-mode token`, only the latest completely matched tool exchange
is eligible. The default stable mode also requires an explicit
`X-TokenFold-Session-Id` and one unambiguous upstream credential. Stable replay
is scoped to the routed destination, model, operation, query and credentials.
For a live session, later calls must append to the prior `contents` and keep
other wire bytes unchanged. If Tokenfold cannot establish the prior wire
prefix, including when the request grows past the compression limit, it
returns a local `409` instead of sending incompatible history. A request
bypass, host `--no-compress`, or Observe mode opts out; no continuity is
claimed across that gap. Start a new session to establish a fresh baseline.
Without a session, stable mode passes the body through. Only fingerprints
are kept in the bounded session ledger. Expiry, eviction, or an in-memory
restart without the optional ledger starts a new, unqualified history; this
does not prove a provider cache hit.

Only function-response JSON can have whitespace removed; replay applies only
the exact edit previously proved at that position. Unknown earlier results,
role text, media and signed parts are kept byte-for-byte. During opted-in
rewriting, Tokenfold rejects
requests locally if it cannot prove the protected parts unambiguously, detects
a secret in one, or would have to change one to mask a secret. Gemini does
not publish reversible originals. Local savings are estimated; the model
comes from the path, not the JSON body.

Native Gemini response accounting is separate and also works without opting
into rewriting. Successful JSON-object or SSE responses (`?alt=sse`) stay
byte-for-byte unchanged. SSE usage requires one JSON `data` line per event
and a blank line (LF or CRLF). Tokenfold uses an explicit `totalTokenCount`
from the latest snapshot, never a derived total. Cache-read and reasoning
counts are recorded only when reported. JSON-array streams are not covered.

### Anthropic cache layout diagnostics

The proxy checks [Anthropic Messages cache markers](https://platform.claude.com/docs/en/build-with-claude/prompt-caching)
on eligible JSON generation and count requests. It reports the first definite
layout issue to stderr: an invalid marker, unsupported placement, too many
breakpoints, out-of-order TTLs, or a conflicting automatic TTL. The check runs
after the proxy chooses the outgoing bytes, uses only spare inspection time,
and skips ambiguous JSON or uncertain automatic targets. It never moves or
inserts a marker, retries a provider call, or rejects the request. No warning
does not prove provider acceptance or a cache hit.

As a separate advisory, a standalone ISO date in Anthropic system text may
produce `system_prompt_date`, since changing early prompt text can reduce cache
reuse. The diagnostic does not log the prompt or change forwarded bytes. It
only inspects bounded text within the available inspection time.

### Freeze the provider prefix

Set `frozen_prefix_messages` under `[policy]` to leave the first N entries in
`messages` (or provider `input`/`contents`) unchanged by optional rewrites.
The default is `0`. A nonzero value is incompatible with whole-envelope
minification. A parallel result batch that crosses the
boundary stays entirely inline. Top-level system instructions and the tool
catalog also stay unchanged; to prune reversibly with a frozen prefix, declare
the compatible retrieval tool before freezing it.

`/v1/compress` accepts `frozen_prefix_messages` as a nonnegative integer. A
request can raise but cannot lower the host's minimum. For byte-exact input
formatting, use a provider envelope as `content`, rather than the `messages`
shortcut (which accepts parsed JSON). Mandatory masking may still change a
frozen value. The setting is an explicit boundary, not automatic cache-lineage
detection.

### Anthropic token counts

Anthropic `POST /v1/messages/count_tokens` uses the matching Messages route's
compression policy and reads the same session context. It forwards to the
count endpoint, not the generation endpoint, and never publishes observation
commitments or stored originals. Tokenfold treats a count as a projection,
not observed generation usage. It does not establish provider billing.
With reversible forwarding and storage consent, the count can reuse a plan
only if every reference it adds points to a verified live original in the
allowed store and the host quota admits it. If verification fails or originals have
not been stored yet, the proxy counts the unpruned input and reports
`X-TokenFold-Skip-Reason: count_originals_unavailable` (or `deadline` when the
check expires). That count does not predict a later request that successfully
publishes new originals. A count is not a reservation of storage or policy.

### Proactive session expansion

`--expand-budget-tokens 4096 --fidelity reversible` opts a dedicated proxy
into BM25 lookup on later user turns. Use a private filesystem retrieval store.
Both the original and later request need `X-TokenFold-Store-Originals: true`,
the same nonempty `X-TokenFold-Session-Id`, provider credential, namespace,
model and upstream route. Use a fresh, unpredictable session ID per conversation.
The proxy does not infer permission from a reference in the prompt.

On a matching OpenAI Chat, Responses or Anthropic Messages text turn, the
proxy appends whole matching originals to the final user text as a JSON array
labeled untrusted data. This sends previously stored text to the provider
again and can increase input cost. The label is not a prompt-injection defense;
enable only for trusted workloads. No extra provider request is made.
`X-TokenFold-Expansion: bm25` signals expansion on a successful response.
Counts use the byte heuristic. The flag accepts 1–8192; each added wire byte
(including escapes and framing) consumes one unit as a conservative bound.

Only hashes from successful forwarded requests are remembered in memory,
for at most 128 sessions and 64 originals each. Restart clears the grants.
Expiry, namespace policy, restore limits and a 256 KiB lookup cap apply.
No expansion on count requests, explicit token targets, signed or protected
content, or ambiguous inputs. The option is off by default and CLI-only.

### Proxy-side retrieval

Start a dedicated proxy with `--retrieve-tool --fidelity reversible` and a private
`--retrieval-store-path`. The flag is command-line only and off by default.
Requests still require `X-TokenFold-Store-Originals: true`. This can incur up to
three additional provider turns, plus configured transport retries. Each turn
has its own measurement under the original request ID. The receipt keeps the original
`saved_tokens` and adds `retrieval_cost`: intermediate output plus follow-up
prompt tokens, and signed `net_saved_tokens` after subtracting that overhead.
These are token counts, not billing amounts. Missing usage, retries or ambiguous
cache accounting leave both cost fields null.

For OpenAI Chat, Responses and Anthropic Messages, the proxy answers only
retrieval-only calls to its own injected tool. It can return each original
published for this request once, in the same namespace and to the same upstream.
The limit is eight calls per turn and 8 MiB of restored content in total;
lower restore and request limits still apply. Rate limits and the exchange
deadline apply across turns. A local spend budget disables automatic follow-ups.

Client-owned tools, mixed calls, unresolved references, signed or idempotency-key
requests and streaming responses pass through without automatic resolution.
Only unencoded HTTP 200 JSON responses with known length at most 1 MiB are
inspected. The response cache is bypassed for eligible requests. After a
follow-up the client receives provider usage without projection.

### Explicit conversation trimming

Start a dedicated proxy with `--allow-trim --fidelity reversible --cache-mode token`
and a private filesystem retrieval store with a TTL of at least 86,400 seconds.
The operator flag is command-line only. Each request must also send both:

```text
X-TokenFold-Keep-Last-Turns: 2
X-TokenFold-Store-Originals: true
```

The positive count includes the latest user turn. It cannot be below the
configured recent-turn protection. Missing consent, invalid counts or a trim
request to a disabled forwarding route return HTTP 400. This replaces ordinary
reversible pruning for that request. It can change the answer: the model will
no longer see the removed history. Never enable this for conversations whose
earlier messages must stay visible.

For simple alternating text turns in Chat Completions, Responses or Messages,
the proxy keeps initial instructions and stores the removed pairs as a JSON
array before adding a retrieval marker to the first retained user message.
Use that marker with `/v1/retrieve`. A successful trim returns
`X-TokenFold-Trimmed-Turns` and an estimated whole-request token delta.
Protected, ambiguous, tool-bearing or already marked messages are not
trimmed. Failed publication, a deadline or no savings keeps the safe baseline.
Count-only requests cannot publish originals. This is not a transcript
archive: configured expiry still applies.

### Opt in to reversible provider forwarding

Set `--fidelity reversible` (or `[proxy] fidelity = "reversible"`) to enable
adapter-based forwarding. The default is `lossless`; this setting does not
change the local `/v1/compress` endpoint. On a supported generation route, the
client must also send `X-TokenFold-Store-Originals: true` and use an allowed
namespace (`X-TokenFold-Retrieve-Store`, or `default` when omitted). Restrict namespaces with
`TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES` on a shared proxy. Reversible
pruning needs a filesystem store and uses the host retention limits and
`[policy] keep_ratio` (default `0.5` for this forwarding path).

The proxy sends new references only after it stores the selected records as
one batch. If a declaration is needed, `tokenfold_retrieve` is included in
the byte and token savings check. It is not executed on the response path by
this setting. The proxy does not store records from a request it had to mask,
and bypassed, observe-only, and count-only calls cannot publish new references.

A client-provided retrieval declaration is left unchanged. Only the known
Tokenfold argument schema can authorize new references through a direct
declaration. A recognized MCP alias suppresses duplicate injection; the name
alone does not prove that the client can execute it or access the same store.
Replayed tool results containing retrieval references, and results answering
the retrieval tool itself, are kept byte-for-byte by the observation adapter.

### Experimental Select v3 ranking on a dedicated proxy

After [provisioning and approving a local worker](../packages/tokenfold-select-runtime/README.md),
pass its configuration directly to the proxy. Do not use a model directory or
the separate experimental CLI scorer configuration. For a CPU worker,
the [INT8 setup](../packages/tokenfold-select-runtime/README.md#experimental-cpu-int8)
uses a separately verified encoder. Pass the resulting approval file
to the same flag. The proxy never converts a model at launch.

**Upgrading an existing worker?** The runtime source has changed. Provision
a new approval and environment before switching the proxy to this runtime.
Do not reuse a previous approval with different source files or edit its
pins. To roll back, remove `--select-runtime` and restart the proxy.

```sh
tokenfold-proxy --upstream https://api.openai.com --cache-mode token \
  --fidelity reversible --retrieval-store-path /private/tokenfold/store \
  --select-runtime /private/tokenfold/select-runtime.json
```

The proxy checks the approval at startup and warms a resident worker.
CUDA warmup includes a synthetic local score so kernel initialization
happens before the worker accepts user text. An
invalid approval fails startup. Use only with a trusted client that can
retrieve omissions and explicitly sends `X-TokenFold-Store-Originals: true`.
The same authorized namespace, storage and retrieval requirements above apply.
This flag does not enable storage for ordinary agent launches.

On eligible Chat, Responses and Messages tool results, Core first tries
structural compression. For unchanged prose with a matching query, the
worker can rank the original spans against the latest user text. This can
hide relevant evidence even though the omitted bytes are recoverable.
The planner keeps the first and last spans and the strongest lexical match.
It considers the highest-scoring quarter of the spans (including ties)
for the remaining space rather than filling it with lower-ranked text.
The scorer does not rewrite the retained spans. A ranked plan must reduce
the original and not exceed an available lexical text plan's token count.

With this experimental flag, Select can spend up to 2,990 ms from the
start of request processing on one scoring attempt. A shorter host deadline
reduces this limit, reserving 10 ms for the planner. CPU inference may add
seconds to an eligible request. Cold, unavailable,
busy, over-budget or unqualified scores leave the existing reversible
planner in control. Count-only operations do not invoke Select. Stable cache
mode is excluded; the proxy never downloads weights. Omit `--select-runtime`
to disable ranking. This does not change the SDK, MCP or default proxy.

### Local compression sessions

Set `session_id` in a `/v1/compress` JSON request, or use
`X-TokenFold-Session-Id`. If you send both, they must match. Use a distinct ID
for each conversation. The ID is a conversation selector, not an authorization
credential. A session selects the observation adapter for provider payloads.
Generic data remains stateless; calls that keep the baseline or reject the
request do not make commitments. The forwarding `--observe` flag does not change
local compression calls.

Replay the returned provider bytes under the same session ID. Already
committed tool results and approved role replacements stay byte-for-byte as
supplied, even if a later request changes representation. New results can
still be compressed. The ledger does not reconstruct a caller-edited prefix,
and unknown, expired or evicted sessions have no replay guarantee. Combine
this with `frozen_prefix_messages` when the caller knows the prefix boundary.

Explicit reversible provider requests use the same replay contract when pruning
is authorized and the request declares a compatible retrieval tool. The proxy
returns new retrieval references only after it stores the originals and records
the verified session output. If either step fails, it returns the masked
baseline without new references. Reversible edits that would exceed the
session's fingerprint capacity also keep the baseline rather than returning
output that the session cannot record.

`/v1/compress` has no general read-only preview flag. An eligible request with an
explicit session can commit an edit. Use the CLI `inspect` command for local
analysis without committing a session; it is not a preview of the proxy's live
ledger. The Anthropic count route above is a separate, noncommitting projection.

### Restart-safe observation commitments

Set `--observation-ledger-path <host-owned-file>` to retain explicit session
commitments across restarts for local compression sessions and stable provider
forwarding. The default remains in-memory. The snapshot contains SHA-256 session/content
fingerprints, expiry metadata and, for lossless upstream observations, the
pinned compression settings. It never contains raw session IDs or observation
text. The host must protect this file and its directory with service-account
permissions. One proxy owns an OS file lock for its lifetime; simultaneous owners refuse
startup rather than overwrite each other's commitments.

Snapshots are staged, synced and renamed, limited to 64 MiB, the configured session count
and 256 fingerprints per session. Expired commitments are not revived on restart; reduced
TTLs are applied to original commitment age. Corruption, incompatible versions or future
wall-clock metadata refuse startup. A failed write clears trust and stops new commitments
until restart. With a regressed wall clock, operators must not restore an older snapshot as
an authoritative current ledger. This does not promise provider cache hits or compact history.
With a positive compression deadline, a busy ledger or unfinished fingerprinting keeps
the verified baseline. Persistent snapshots stream into a temporary file. For a timed request,
staging stops early to leave up to 10 ms (at most half of the compression deadline) for
synchronous disk flush and replacement. The deadline is checked again before replacing the
previous snapshot; a canceled write leaves that snapshot intact. Individual disk operations
can still add latency; the compression deadline does not bound filesystem or network I/O.

In stable mode, the proxy can also recognize replay without an
explicit session ID. It requires a supported bearer/API-key credential, the same
upstream route and model, and a usable provider conversation ID or first visible
assistant tool-call ID. A changing `previous_response_id` alone is not a lineage.
Ambiguous envelopes, anonymous requests, and unsupported credentials do not gain
inferred session state. Scope includes the outbound credential and account
headers; neither is written to the ledger. A recognized lossless session pins
its first accepted observation policy, including representation and preset,
so the original input can be reprocessed with the same settings after restart.
Current deadlines and stricter host protections still apply. Count requests may
reuse a pin but never create or renew one; provider observe calls do not publish
commitments. Older digest-only snapshots remain readable but cannot reconstruct a
historical policy. This does not verify provider cache hits or freeze future
engine versions. Reversible forwarding retains its separate storage admission.

### Explicit context selection (experimental)

```sh
tokenfold select context.json --experimental --query "find the failing parser" --target-tokens 512
```

The input is `{"prefix":"...","groups":[{"id":"g1","text":"...","required":true,
"fallback_score":1.0}],"suffix":"..."}`. IDs must be unique; groups are indivisible;
required text and prefix/suffix survive exactly. Without a scorer, declared fallback scores
are used. The assembled prompt is recounted, optional groups are trimmed whole if needed,
and empty/over-budget/no-token-gain selections keep the complete baseline. Token counts
carry local estimator provenance, not a provider chat-template guarantee. Secret-shaped
input is refused before output or scorer invocation. This is an independently gated lossy
selection API; it does not alter compression presets or the existing pruning algorithm.

`--scorer-config approved.json` permits a specifically approved direct-child executable:

```json
{"executable":"<absolute executable path>","executable_sha256":"<approved SHA-256>",
 "arguments":[],"model_revision":"<pinned revision>","approved_by":"<owner>",
 "scratch_root":"<absolute private existing directory>"}
```

The runtime receives paths through `TOKENFOLD_SELECT_REQUEST_PATH` and
`TOKENFOLD_SELECT_RESPONSE_PATH`. The request contains schema version 1, pinned revision,
query and ordered `{id,text}` groups. The response must contain only schema version 1,
matching `model_revision` and `scores: [["g1", 0.5], ...]`, exactly one finite score per ID.
Input is bounded; output is limited to 64 KiB. The executable hash is checked on each run;
no shell or inherited environment is used and stdout/stderr are discarded. Unknown IDs,
revision/schema mismatches, failure or timeout fall back to declared scores. The direct
child is killed and reaped on inference timeout (default 5 s, max 30 s) or library cancellation.
Malformed response diagnostics never echo model-provided values.

The approved runtime **must not launch descendants**; this is a direct-process deadline,
not an OS/network sandbox. Approvers also own auxiliary model/script files, command arguments,
private scratch permissions and resource limits. No model is installed or downloaded.
The receipt is separate version-1 `context_selection` JSON on stderr (or `--receipt-file`),
with no raw context/query/group IDs; selected text goes to stdout (or `--output`). An
unreachable budget is visible in `budget_met: false`, never disguised by empty context.
