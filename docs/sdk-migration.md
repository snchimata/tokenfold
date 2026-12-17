# Migrating from the 0.6 SDK to 0.7

For the previous interface, pin `tokenfold<0.7` and follow the
[0.6 guide](sdk-migration-0.6.md). To migrate, install the released SDK in a clean environment:

| Runtime | Install | Verify locally |
| --- | --- | --- |
| Python 3.11+ | `python -m pip install tokenfold==0.7.0` | [Python quickstart](../examples/quickstart.py) |
| Node.js 22+ | `npm install --save-exact tokenfold@0.7.0` | [Node quickstart](../examples/quickstart.mjs) |

[Run the examples](../examples/README.md) before switching your application.
Neither SDK needs a proxy or provider credentials for local preparation.

## API changes

| 0.6 | 0.7 |
| --- | --- |
| `fit(Data(value), target_tokens=n).require_met()` | `prepare(value, target_tokens=n, require_target=True).output` |
| `Request.openai(...)` / `Request.anthropic(...)` | `prepare_request(body, protocol=...)` |
| `FitResult` and `Receipt` | `Decision` and its compression report (2.x) |
| `EncodingCounter` and `ProviderCounter` | The local `model` option, or a `counter` callback with an explicit count basis |
| `lowlevel.compress`, `inspect`, `decode`, `retrieve` | `prepare`, observe mode, and `restore` |
| `tokenfold/cli` | Run the installed `tokenfold` executable; the JS subpath is gone |

Node uses camelCase, for example `prepareRequest`, `targetTokens`, and
`requireTarget`. Core functions do not send requests. Python supports wrappers
for covered OpenAI and Anthropic clients. The Node SDK includes
wrappers for OpenAI and Anthropic; their covered methods are listed below.
For other surfaces, call `prepareRequest` explicitly before sending the
returned request.

Regular SDK calls and client constructors do not read a config file. Use
`Tokenfold.from_config()` in Python or `Tokenfold.fromConfig()` in Node to opt
in to the CLI's config discovery, or pass an explicit TOML path. The SDK reads
the default token target, compressor restrictions, and format hints.
CLI aliases such as `plain_text`, `command_output` and `git_diff` work in the
config file. The SDK also reads the policy
deadline and size thresholds. Only trusted config can set the keep ratio,
savings profile, provider role defaults, or an output reserve.
Per-call options override client defaults, which override file defaults.
Compressor allowlists and disables from config remain restrictions. Config
does not enable storage or authorize a change in fidelity.

For explicitly selected unsigned provider HTTP bodies in a Python application,
see the [ASGI middleware and FastAPI example](asgi.md).

### Simulate without sending or storing a payload

```sh
tokenfold simulate payload.json --format json
tokenfold simulate value.json --json-value
tokenfold simulate request.json --protocol openai_chat
```

`simulate` reads one UTF-8 input (stdin when omitted) and writes one JSON
report to stdout. It neither emits the payload nor writes local state or
contacts a provider. By default it treats the input as source text, like
`prepare(text, mode="observe")`. Use `--json-value` to match a typed value
instead of source text, or `--protocol` to match SDK request preparation
(`openai_chat`, `openai_responses`, `anthropic_messages`, or `gemini_generate`).
Compare provider results using the same serialized request bytes: the SDK
may compact an object before native preparation, whereas the CLI reads the
request as supplied. The command uses the storeless lossless SDK policy and its built-in counter;
pass `--config PATH` to opt into SDK policy settings from a local TOML file.

Top-level `would_save` is the SDK Observe projection. Top-level `tokens_after`
counts the candidate a matching optimize call would return; the nested
`receipt` describes Observe itself, which leaves the original unchanged.
For a deterministic comparison, prepare the same input form with SDK
Optimize and match the format or protocol, representation, model/counter,
compressor settings and effective policy. Compare the projection to the
Optimize receipt's `compressed_tokens`, not to Observe's unchanged count.
When projection is unavailable (for example, when the deadline expires),
`tokens_after` is `null` and `exact` is false. Counts are local, not provider
billing. When `TOKENFOLD_SDK_OFF=1`, the report describes passthrough and has
no savings projection.

The simulation adds two metadata-only fields. `waste` reports positive,
exactly attributable savings in supported categories, with the responsible
transform ID and `tokens_saved`. For standalone inputs these are adopted
pipeline stages, not independently tested savings. Provider requests use
the whole-request delta only when every adopted edit has the same plain
JSON whitespace proof. Redaction, rolled-back candidates, and estimated
counts are not attributed. An empty map means no supported positive
indicator was found; `null` means attribution was unavailable. This is not
an inventory of all waste or a recommendation to enable a transform.

| Waste indicator | Transform |
| --- | --- |
| `json_whitespace` | `json_minify` |
| `repeated_json_fields` | `json_field_fold` |
| `sparse_scalar_arrays` (repeated scalar values encoded in groups) | `scalar_array_fold` |
| `repeated_search_paths` | `search_fold` |
| `repeated_path_prefixes` | `path_fold` |
| `repeated_table_cells` | `table_fold` |
| `repeated_lines` | `line_runs` |
| `repeated_stanzas` | `stanza_runs` |
| `repeated_log_fields` | `log_field_fold` |

`blocks` counts original input, not the compressed candidate. Standalone
input appears as `input`. Provider blocks group disjoint wire spans into
`system`, `user`, `assistant`, `tool_results`, `tool_definitions`, `reasoning`,
`media`, or `other`. Chat and Responses items are counted as serialized
items; Anthropic and Gemini content arrays are broken into parts when
present. Each row includes `tokens` and the local counter's `exact` flag.
These are isolated encodings: omitted framing and cross-block token merges
mean the rows **do not sum to the request count**. There is no payload, tool
name, or message path in these summaries. Unproven shapes, exhausted
deadlines, and inputs exceeding the diagnostic limits (128 KiB or 128
counted provider spans) return `blocks: null` without changing the primary
simulation result. These diagnostics are currently simulation-only.

### Read an SDK ledger window

`stats()` normally reports the current SDK client's in-memory session.
Enable the local ledger explicitly to add historical preparation totals:

```python
from tokenfold import Tokenfold

with Tokenfold(ledger=True) as client:
    client.prepare("Local text to prepare")
    recent = client.stats(since="24h").ledger
```

```js
import { Tokenfold } from 'tokenfold';

const client = new Tokenfold({ ledger: true });
await client.prepare('Local text to prepare');
const recent = client.stats({ since: '24h' }).ledger;
client.close();
```

Without opt-in, no ledger is opened and `since` raises `needs_ledger`.
With opt-in, omit `since` to read all retained SDK rows. The original
top-level `stats()` fields still describe the current session; `since` filters
only the separate `ledger` report. That report includes recorded, changed and
observed call counts, local token totals, exact-counter call counts, and
`would_save` projections separate from realized local savings. It does not
contain provider usage, billed savings, or per-request metadata.

Both the session and ledger report `saved_cost` in USD and
`saved_cost_basis="estimated"` for applied input savings. The rate comes
from the standard text price table for the explicit preparation
model or the provider request model, not a tokenizer override. An explicit
model profile enables [local price overrides](configuration.md#local-text-price-overrides);
a provider wire model alone does not grant access to local configuration. Cache
discounts, output charges and actual billing are outside this estimate.
Observe projections never contribute. Both fields are null if no counted
call has a known rate or if any positive savings lack a rate, including
older ledger rows. The opt-in ledger stores the input rate in nanodollars
per token, not a request model ID.

The SDK uses the ordinary `ledger.db` under the shared Tokenfold data root or
an explicit `data_dir` / `dataDir`. Use a trusted, caller-owned absolute
directory. SDK totals include every `surface=sdk` row there, not just one
client or retrieval namespace; use separate data roots to isolate apps.
The file isn't created until the first eligible completed preparation can
be recorded. Failed or uncountable preparations, simulations, and SDK-off
calls do not append. Writes are best effort: contention or an unavailable
path can leave a result out without failing the preparation. Reads report an
invalid or oversized ledger (over 16 MiB) as unavailable, not partial totals.
If a read races an append and sees an incomplete record, try again after the
write finishes. There is no upload or automatic SDK ledger cleanup.

### Prepare a Bedrock Converse request before signing

Pass ordinary Python request kwargs to `prepare_converse` before handing them
to your existing AWS SDK. Use the same helper with `converse_stream`:

```python
from tokenfold.integrations.bedrock import prepare_converse

# bedrock is your already configured Bedrock Runtime client.
prepared = prepare_converse({"modelId": model_id, "messages": messages})
response = bedrock.converse(**prepared)
```

Only embedded JSON **text** in the newest complete, successful client-tool
exchange is eligible. The helper can remove JSON whitespace but not change
literal content. It does not change structured `json` results, older
messages, media, tools, or credentials. If the request carries reasoning,
cache checkpoints, or a guardrail, or the tool calls and results do not match
unambiguously, it returns the original request. Unsupported, over-limit, and
unchanged requests also pass through. Keep the exact `prepared["messages"]`
you send as conversation history for subsequent calls; do not modify request
objects concurrently with preparation. [AWS documents Converse tool use and
reasoning signature requirements](https://docs.aws.amazon.com/bedrock/latest/userguide/conversation-inference.html).

Tokenfold does not construct an AWS client, sign requests, or send anything.
The caller's SDK owns authentication, signing, retries, and streaming. Local
contract tests use Botocore's request serializer without a client or
credentials; they do not test AWS service responses, billing, or a re-signing
gateway. Never put this helper after signing a request.

### Keep selected provider units out of compression

```python
from tokenfold import prepare_request

result = prepare_request(body, protocol="openai_chat",
                         protect=lambda unit: unit.tool == "read_private")
```

```js
import { prepareRequest } from 'tokenfold';

const result = await prepareRequest(body, {
  protocol: 'openai_chat', protect: unit => unit.tool === 'read_private'
});
```

The synchronous callback sees only metadata for otherwise eligible units:
role, sanitized tool name (or null), kind and UTF-8 byte size. Python
`ProtectUnit` and Node `ProtectionUnit` expose neither content nor paths.
Return a boolean: true vetoes compression of the unit and its linked group.
Client protection runs first; a request can add protections but cannot undo
a veto or bypass built-in safeguards. This applies to provider preparation,
including raw Gemini JSON and supported wrappers, not plain text preparation.
Throws and non-boolean results (including promises) cause `bad_option` in
direct preparation. Wrappers pass through the original call on preparation
failure. Protection is not redaction: the provider still receives the content.

### Wrap an OpenAI client in Node.js

```js
import OpenAI from 'openai';
import { wrap } from 'tokenfold';

const original = new OpenAI();
const client = wrap(original);
```

The Node wrapper prepares eligible linked tool-result text in
`chat.completions.create` and `responses.create`, using the same lossless
native planner as the Python wrappers. The wrapped client sends each call
through the original provider method, with no changes to the original client
or request. It returns the provider's own promise, including `asResponse()`
and `withResponse()`, and does not read the result or stream. Install OpenAI's
SDK separately; Tokenfold adds no transport or retries.

By default both methods are covered. To restrict wrapping to one, set
`protocol: 'openai_chat'` or `'openai_responses'`. Use
`policy: { frozenPrefixMessages: n }` to keep the first `n` entries out of
the rewrite. The wrapper leaves tools, unrelated arguments, cache-marked
tool blocks and reasoning intact. It passes through unsupported object
shapes (including accessors on objects it would copy), requests exceeding
the 32 KiB projection or copy-width limits,
expired deadlines and calls made with `TOKENFOLD_SDK_OFF=1`. The projection
limit does not bound the size or enumeration time of the caller's whole object.
Other helpers (including parsing and convenience
stream helpers) are not rewritten. The wrapper only supports lossless JSON,
not target fitting or counter or receipt hooks. Use `prepareRequest` for
explicit preparation.

### Wrap an Anthropic client in Node.js

```js
import Anthropic from '@anthropic-ai/sdk';
import { wrap } from 'tokenfold';

const client = wrap(new Anthropic());
```

Use the original `messages.create` API with or without `stream: true`, or
`messages.stream` for the provider's stream helper. The wrapper returns
Anthropic's own promise or stream handle unchanged. Configure authentication,
transport, and retries on the original client. Beta, parse, batch, and
token-counting helpers are not wrapped.

Only eligible linked tool results in the final user message can change. Prior
messages, signed thinking, opaque content, IDs and unrelated fields are
left untouched. The wrapper forwards the original request unchanged if the
latest user turn includes a cache marker or the request has top-level automatic
cache control. If you've already sent the final user message, set
`policy: { frozenPrefixMessages: n }` to include it in the protected prefix.
The same size, shape and lossless-only limits apply as for OpenAI. Choose
`protocol: 'anthropic_messages'` to select this wrapper explicitly.

### Wrap a Vercel AI Gateway LanguageModel V4 in Node.js

```js
import { wrap } from 'tokenfold';

const model = wrap(applicationGatewayModel, { protocol: 'ai_sdk' });
```

Use the wrapped model where your app already uses a Vercel AI Gateway V4
model. Tokenfold supports Gateway V4 only, not other model versions,
non-Gateway adapters or model ID strings. It does not import the AI SDK. Authentication,
routing, retries and streaming still belong to your chosen model and app.

Only scalar text from a complete client tool-result group at the end of the
prompt can change, and only through the lossless planner. Earlier prompt
rows stay untouched. Provider-specific options on the call or latest group,
hosted tools, signed or opaque parts, approvals, errors, and structured or
multimodal tool results make the wrapper pass through the original call.
Set `policy.frozenPrefixMessages` to include the final tool message if it
was previously sent. `doGenerate` and `doStream` return the model's original
thenable or promise unchanged.

For a JSON-compatible Gateway V4 prompt ending in a complete assistant/tool
pair with text results, you can prepare the prompt array directly:

```ts
const decision = await prepareRequest(prompt, { protocol: 'ai_sdk' });
const preparedPrompt = decision.output;
```

Manual preparation has no model or call options to inspect. Use it only when
you know the provider and tool definitions are eligible; otherwise use the
wrapper. An unsupported prompt rejects with `InputError` rather than silently
editing an ambiguous result. The same wrapper policies and protection hooks
apply. Full-prompt budgets, counters and receipt callbacks are not supported.
The receipt describes the native tool projection (`tokenfold:wrapper-skeleton`),
not the prompt or billable usage. Decision token counts and savings are null.

Offline tests use `ai@7.0.181` / `@ai-sdk/provider@4.0.39` and the
`@ai-sdk/gateway@4.0.154` adapter with injected responses. They establish how
the Gateway client serializes text, not downstream provider caching, token
usage or billing.

### Prepare explicit Gemini requests

Pass `protocol="gemini_generate"` to Python `prepare_request` or Node
`prepareRequest` for a native GenerateContent JSON object with explicit
`contents`. The SDK does not call Gemini. It can only remove whitespace
inside an unsigned `functionResponse.response` object matched to a unique
`functionCall` in the latest model/user exchange. The native wire path keeps
all bytes outside the selected object, including earlier turns, cached
content references, and raw `thoughtSignature` fields. Typed inputs are
already serialized compactly and usually have nothing to minify.

If your application already owns the serialized GenerateContent request
body, prepare that UTF-8 JSON text directly:

```python
decision = tokenfold.prepare_request_json(raw_json, protocol="gemini_generate")
body_to_send = decision.output
```

```js
const decision = await tokenfold.prepareRequestJson(rawJson, { protocol: 'gemini_generate' });
const bodyToSend = decision.output;
```

Both methods (also available on a `Tokenfold` client) take a string of up to
8 MiB in UTF-8 and return a decision whose output is still JSON text. Send
that text directly through your application-owned transport; parsing it back
into an object and calling the typed Gemini client would reserialize it and
lose the byte savings. The raw methods enforce lossless JSON and accept
observe/passthrough modes, a model or token target, deadline/frozen-prefix/
minimum-unit policy, and the existing counter and receipt hooks. Node also
accepts an abort signal. They never send requests or handle credentials.

This path supports only lossless JSON representation. Folded and lossy
preparation are refused; it does not emit retrieval markers, write originals,
or edit role text. Duplicate JSON keys are refused before rewriting; ambiguous
links, malformed thought flags, protected parts, and unsupported tool shapes
stay inline. Built-in Gemini counts are estimates and cannot satisfy a
required token budget. An explicit exact host counter can verify a hard
target if it counts the whole request and the result fits. Observe returns
the original input and projects savings only from a verified candidate;
Passthrough leaves it unchanged without a projection. Keep the output you
actually sent if you append another turn: the stateless SDK does not
reconstruct a previously compressed prefix from old originals.

This support does not enable Gemini provider-client wrappers, automatic
function calling, chat helpers, or provider-side cache or billing qualification.

### Pass context between local processes

SharedContext is client-only. Open both processes with `store=True` in Python
or `store: true` in Node, the same `namespace`, and the same trusted absolute
`data_dir` / `dataDir` (or the same default user data directory). Do not put
the store in a shared or externally writable directory.

```python
from tokenfold import Tokenfold

with Tokenfold(store=True, namespace="inventory") as tf:
    saved = tf.save({"parts": ["bolt", "washer"]}, key="next-task", ttl=120)
    assert tf.load(saved["key"]) == {"parts": ["bolt", "washer"]}
    assert tf.keys() == ["next-task"]
    assert tf.delete("next-task")
```

```js
import { Tokenfold } from 'tokenfold';

const tf = new Tokenfold({ store: true, namespace: 'inventory' });
try {
  const { key } = await tf.save({ parts: ['bolt', 'washer'] }, { key: 'next-task', ttl: 120 });
  const value = await tf.load(key);
  console.log(value.parts, await tf.keys());
  await tf.delete(key);
} finally {
  tf.close();
}
```

`save` returns a `key` and the compact text `output`; strings stay strings and
are not parsed as JSON. Omit `key` to generate one. A supplied key is
case-sensitive, 1–64 ASCII letters, digits, hyphens or underscores; saving
again with the same key atomically replaces its value. A key is not a secret
or an authorization token. `load` takes a handoff key, not a retrieval
marker. Missing keys and expired entries raise `MissingError` (`not_found` or
`expired`). `keys()` lists live keys without their values; `delete()` removes
the stored original and reports whether it existed. None of these calls
contacts a provider. If `TOKENFOLD_SDK_OFF=1`, handoff calls raise
`UnavailableError(code="env_off")` without touching the store.

These methods provide exact handoff and a compact view, not a compressor
preset. Use `prepare` separately to optimize context intended for a model.

### Run a local handoff with an agent framework

In a fresh Python 3.12 environment with the Tokenfold wheel installed, run
these commands from the repository root. The optional dependencies are for
the examples only. No provider key or model call is needed.

```sh
python -m pip install -r python-tests/requirements-handoff.txt
python examples/handoff_crewai.py
python examples/handoff_langgraph.py
python examples/handoff_agents.py
```

The CrewAI tools pass a key, the LangGraph nodes keep the original out of
graph state, and the Agents SDK tool receives its store path through local
context rather than model-controlled arguments. Each example uses a private
temporary directory, deletes the entry after reading it, and prints
`handoff ok`. A production reader needs the same trusted directory and
namespace as the writer. A key alone never grants access.

### Handoff limits

TTL is in whole seconds (1–604800, default 7 days). Expired values are not
returned but can remain on disk until deleted or reclaimed when the namespace
is full. Each namespace holds up to 128 entries of at most 1 MiB of compact
JSON each; saving a new key at capacity reclaims an expired entry or raises
`RefusedError(code="store_full")`. Recognized secret-shaped keys or data
are refused before writing (`secret_detected`). The screen also checks escaped
JSON string literals. `load` rechecks older values and returns `secret_detected`
instead of exposing a match. The entry stays on disk until you delete it or it
expires and is reclaimed. Screen sensitive data yourself before saving.

### Local setup and preparation

Use `tokenfold.doctor()` in Python or `await doctor()` in Node to diagnose local
setup. The client method also checks its explicitly configured store. The report
includes native and runtime versions, discoverable provider package versions,
the live SDK off switch, and checks for the data directory, store, tokenizer,
and existing `ledger.db` lock under the data directory. This does not enable
SDK analytics or read configured CLI analytics settings. Select is reported as
not configured. No provider code or worker is run, and the SDK marks proxy,
TLS, and agent checks `not_run` with reason `cli_only`.

Run these checks with trusted paths and ancestor directories. A missing
directory is not created; each existing data or store directory is checked with
one empty file opened with exclusive creation and then removed. Ledger checks
do not open relative paths, create locks, or follow a linked ledger or lock
file. They skip a lock whose file identity cannot be verified. The report
contains no paths or raw errors. `tokenfold doctor --json` adds shared checks
under `local` without changing its existing fields. That section uses only
trusted configuration (explicit flag, environment, or user config); legacy
fields still report local project config discovery.

A positive SDK deadline limits optional preparation. An unchanged fallback
must still pass mandatory safety checks. A very small input can finish
those checks after the optional deadline; if admission cannot be verified,
the SDK returns no output. An unavailable token count never satisfies a hard
target. An explicit zero deadline still skips optional preparation.

For linked OpenAI Chat, OpenAI Responses, or Anthropic Messages tool results
containing up to 16 non-JSON numeric scalars or text parts across the request,
`prepare_request` / `prepareRequest` can return the original request with a
`not_json` skip and unavailable counts. It does not count or store a substitute.
Python also preserves unsupported typed values at those text slots, such
as `datetime`, `Decimal`, or `bytes`, without inspecting or rendering them.
Node preserves `Date` and `Uint8Array` (including `Buffer`) there, but not
arbitrary class instances.
Other non-JSON shapes may still be rejected, as is unverified tool linkage. This
check does not validate the provider's complete request schema.
Node SDK JSON inputs must use plain arrays and records; Proxies and Array
subclasses are rejected before their serialization hooks can run.

Python wrappers keep unsupported non-JSON scalars and typed values, such as
non-finite numbers or bytes, unchanged in provider tool results. When a local
projection omits such a value, the receipt reports an informational warning and
`stats().skips["not_json"]` counts the call once. This diagnostic does not inspect
nested values inside plain lists or dictionaries supplied as text. Independent
eligible tool groups can still be prepared; the warning does not verify
provider linkage or count the opaque text.

For SDK preparation and Python wrapping, skip diagnostics report only recognized
reason codes visible in a completed decision or its receipt. Repeated reasons
within a call are reported once. They do not include tool names, paths, input,
or private candidate reasons not shown in an observe receipt. Python logs at
`DEBUG` on the `tokenfold` logger without installing a handler. Node publishes
`{ reason }` on the `tokenfold:sdk:skip` diagnostics channel. Node subscribers
must not throw: [Node's diagnostics channel reports subscriber exceptions as
uncaught exceptions](https://nodejs.org/api/diagnostics_channel.html#diagnostics_channelsubscribename-onmessage).

By default, SDK provider calls use the bundled model registry. Naming a model
in the request does not load local overrides. The explicit SDK `model` option
can still select a trusted profile from the configured `models.toml`.

In `prepare`, use `format="auto"`, `"text"`, or a detector label such as
`"json"`, `"build_log"`, `"diff"`, or `"code:rust"`. Passing
`"json_messages"` treats the input as JSON data, not a provider request:
it cannot rewrite embedded message content. Other detector hints are for
string inputs.

Git porcelain v2 output with a stash count remains protected when branch headers
or structured status records identify it. A stash-like heading alone is not a Git status.

`format="search"` opts in to a lossless fold for repeated paths in
`path:line:excerpt` search output. It preserves line numbers, excerpt bytes, and
line endings. Pass the folded text to `restore` to recover the original.

For other plain-text output, opt in with `compressors=["path_fold"]` for path
listings (including files in distinct folders under a shared root),
`["line_runs"]` for adjacent identical lines, or `["stanza_runs"]`
for adjacent identical blocks including their blank-line separators. These lossless folds
only replace the input when they save tokens; `restore` reproduces the original
bytes, including line endings. In the CLI, opt in with `--enable <id>` and
recover with `tokenfold decode`. SDK `disable=["native_folds"]` or CLI
`--disable native_folds` disables all five, including `search_fold` and `table_fold`.

With `--enable path_fold --experimental`, LF-terminated relative path
listings can use the reserved heading `Paths (brace expansion v1):`.
Adjacent siblings appear as `src/{a.rs,b.rs}`. Only ASCII letters, digits,
dots, underscores and hyphens are accepted within components, excluding
`.` and `..`. This is data, not a shell command. Use a compatible decoder.
Without experimental mode, path folding retains the dictionary format.

With `--enable line_runs --experimental`, newline-terminated output can use
`__tf_lines1__`: each complete line follows its occurrence count in input order.
Use a decoder that supports this frame before opting in. Without experimental
mode, `line_runs` keeps the original dictionary format.

For lossless tables use `compressors=["table_fold"]` or `--enable table_fold`.
Repeated long cells are stored once in the output dictionary. All rows,
quoting, alignment, and delimiters are restored exactly without a store.
This uses the same supported table layouts as `table_select` but never
omits rows. The result is a Tokenfold text frame, not directly parseable CSV.

For shell output, use `format="build_log"` and
`compressors=["terminal_cleanup"]` (CLI: `--format command --enable terminal_cleanup`).
Complete color, title, hyperlink, and supported mode controls are stored in an
escaped dictionary rather than emitted as active terminal controls. Restore
recovers the exact source. Lossless folding also recognizes the exact progress
redraw sequence `\r\x1b[2K` and preserves both updates. Repeated color
sequences can use `__tf_sgr1__`. Only the experimental policy (CLI:
`--experimental --enable terminal_cleanup`) prefers `__tf_sgr2__` when all style offsets
fit two decimal digits. Exact recovery does not guarantee answer accuracy.
Both keep the diagnostic text together and require a compatible 0.7 decoder.
Older terminal frames remain readable. Reversible preparation with an authorized store
can also replace runs of dense control-only lines with references. Visible
lines remain inline; unsupported or unfinished controls are not rewritten.

For mixed text and command output, opt in with `compressors=["mixed_sections"]`
(CLI: `--enable mixed_sections`). Ordinary text and non-JSON code fences stay
inline. Recognized JSON and build-log spans can be compacted in place while
`restore` (CLI: `tokenfold decode`) reconstructs the original bytes. JSON
layout is changed only when the original spelling and whitespace can be
recovered exactly. `representation="json"` leaves JSON containers in their
original shape; column folding requires a folded representation.
With an authorized store and reversible fidelity, `mixed_sections` can also
reference omitted bytes from individual log and unified-diff sections. It keeps
diagnostics and patch headers visible and leaves other sections intact. References
are emitted only after the whole candidate clears admission and the originals are
committed. For the CLI, provide a keep ratio or target and a retrieval store;
each emitted reference can be read with `tokenfold retrieve`. Use SDK `restore`
with the same store to reconstruct the whole response. A pruned diff view is not
an applyable patch.

Lossless CLI, MCP and local HTTP calls that explicitly declare
`openai_json` or `anthropic_json` use the same tool-result rules as SDK
provider preparation. They still apply mandatory local redaction and report
their own transport. This does not change automatic format selection or opt
in to upstream forwarding.

For direct provider preparation, `policy.compress_system` and
`policy.compress_user_messages` opt eligible system or earlier user text
into lossless preparation. Assistant text, the latest user message, and
items protected by `policy.frozen_prefix_messages` remain unchanged. These
role opt-ins cannot be passed to standalone `prepare` or to `wrap`; defaults
are ignored there. In Node use `compressSystem`, `compressUserMessages`,
and `frozenPrefixMessages`. Wrapper preparation continues to touch only
eligible tool results.

`policy.protect_recent_turns` (`protectRecentTurns` in Node) keeps tool results
in the newest N user-led turns free of omissions, including omissions that would
otherwise use retrieval. It defaults to zero. Lossless edits remain available.
Set it in trusted `[policy]` configuration or per provider request; a request
can raise but cannot lower the trusted setting. Tool-result-only Anthropic user
messages do not start a new turn. Independently, a clear leading analysis request
such as “Please analyze …” or “Audit …” in the latest user text prevents omissions
across the request. This is a narrow intent check, not a general classifier.

Recognized audio, image, video and document parts stay inline. Their entries appear in
`receipt.passthrough` with their JSON pointer and an unavailable token count.
This includes Chat files and image URLs, Responses input files, images and
computer screenshots, Messages documents and images, and Gemini blobs
(including function response attachments). A Gemini URI with no recognized
MIME family is reported as a file, without guessing its type. Tokenfold cannot infer provider tokens from a file ID,
URL or Base64 text, so native estimates cannot certify a hard budget for these
requests. The offline `tokenfold inspect-documents` page estimate is not a hard count.
Python wrappers pass audio shape information to the planner without serializing
the audio itself. See the [OpenAI audio guide](https://developers.openai.com/api/docs/guides/audio-chat-completions)
and [Gemini content fields](https://docs.cloud.google.com/gemini-enterprise-agent-platform/reference/rest/Shared.Types/Content).

A required budget needs an exact local count of the prepared scope. The SDK
raises `BudgetError` if it cannot verify that limit; it does not return a payload
on that error. This is not a provider billing measurement. `mode="observe"`
returns the original and reports projected savings separately.

`stats().skips` counts each reason once per call, even when more than one
unit was skipped for that reason. A call can both compress one unit and
report a skip on another. The counters do not expose the protected text.

For direct provider preparation, `policy.reserve_output_tokens`
(`reserveOutputTokens` in Node) uses the model named in the request to set a
local input limit. If `target_tokens` is also set, the stricter limit wins.
A caller-supplied counter still counts the whole request; it cannot resolve
an unknown model's limit. Use an explicit target with `require_target` for
hard admission. Standalone `prepare` and `wrap` do not take output reserves.

Lossless is the default. `representation="folded"` is opt-in. Records with
different fields can share a column list; the layout distinguishes absent keys
from explicit `null` and preserves row order and each row's key order. Values
remain inline, not in a value dictionary. For exact recovery
of stored rows, choose `fidelity="reversible"` on a client configured with a store.
Provider requests must declare the standard schema returned by `retrieve_tool(protocol)`
in Python or `retrieveTool(protocol)` in Node; a narrowed schema cannot receive new
references. For
irreversible pruning, caller consent requires both `fidelity="lossy"` and
`allow_unrecoverable=True` (`allowUnrecoverable: true` in Node).
A generic JSON hint does not authorize pruning of recognized Responses tool calls
or results, even when the request's `input` has no model field.

For JSON arrays, explicitly select `compressors: ["scalar_array_fold"]` with
the folded representation to group values by JSON type and store duplicate
scalars with counts. The order list lets `restore` reproduce the original
array order. Select this compressor on its own for array-heavy data; it does
not rewrite documents already column-folded. Tokenfold keeps the original when
the fold cannot save tokens or cannot restore the exact JSON values and spelling.

For large numeric arrays, select `compressors: ["json_numeric_summary"]` with
`fidelity="reversible"` and a configured filesystem retrieval store. Tokenfold
can replace an array with its count, minimum, maximum, and a reference to the
original values in order. The summary is opt-in, uses ordinary JSON rather
than the folded representation, and is emitted only if the original is stored
and the request actually shrinks. Provider requests must already declare the
retrieval tool. Pass the summary to `restore` with the same store and namespace.
The CLI equivalent is `tokenfold compress --format json --fidelity reversible
--keep-ratio 1 --enable json_numeric_summary --compressors json_numeric_summary
--retrieval-store <directory>`.

For repetitive search results in OpenAI Responses, the SDK can fold repeated
fields inside eligible text outputs. This is opt-in and applies to eligible
results in the request, not just one named search tool. Keep the original
history and send the prepared copy:

```python
prepared = tokenfold.prepare_request(
    body, protocol="openai_responses", compressors=["mixed_sections", "log_field_fold"]
)
```

In Node use `await tf.prepareRequest(body, { protocol: "openai_responses",
compressors: ["mixed_sections", "log_field_fold"] })`. To reconstruct a
folded string, call `tokenfold.restore(item["output"])` or
`await tf.restore(item.output)` on that changed function result. The
protocol-level restore below is for cross-turn references, not these text
frames. Exact restoration does not guarantee unchanged model answers.

For a workload with both search text and JSON records, use one opt-in
configuration across turns:

```python
prepared = tokenfold.prepare_request(
    body, protocol="openai_responses", representation="folded",
    compressors=["mixed_sections", "log_field_fold", "json_minify", "json_field_fold"],
)
```

This keeps the original search text recoverable byte for byte. For folded
JSON, compare the restored values and key order, not whitespace. Use this
only when the consumer accepts folded rows instead of the original JSON shape.

For repeated JSON records, append `json_fixed_columns` to the four compressors
above to store constant scalar fields once. This requires lossless folded
output. In `__tf_shapes__`, `all_rows_v1` names the constants and `positions`
gives their zero-based positions in the same order. Each row contains only
the varying cells. Preserve key order and use a matching decoder. Older
versions may reject the frame or return it unchanged.

This is an experimental layout for consumers that decode before reading.
Models reading folded rows directly can misidentify fields even when the
decoder restores every value. Omit this ID to retain the prior layout.

Provider preparation can opt into `compressors: ["cross_turn_dedup"]` to
reference verbatim line blocks in earlier live tool results in the same request.
It does not edit the frozen prefix or use a retrieval store. The whole request
must shrink and expand byte-for-byte before this representation is emitted.
Restore the complete serialized request with `await client.restore(text, { protocol: "openai_chat" })`
in Node, `client.restore(text, protocol="openai_chat")` in Python, or
`tokenfold decode --from openai_chat` in the CLI. Use `openai_responses` or
`anthropic_messages` for those request formats. An isolated result does not
contain its referenced source. This explicit provider mode does not use a store
or a restore query. Re-preparing a request that already contains the references
leaves its inline sources untouched.
`TOKENFOLD_SDK_OFF=1` bypasses SDK restore too and returns the supplied text unchanged.
Python wrappers check the switch on each call and pass through the original
arguments without preparing a local projection.

For standalone prose, pass a `query` with reversible fidelity and an authorized
store. `text_select` ranks intact English and CJK spans and keeps headings,
fences, and the opening and closing spans. The returned text may be a reversible
frame rather than plain prose; pass it to `restore` to recover the original
bytes. The whole frame must save tokens, including its markers. Reversible Chat
Completions, Responses, and Messages preparation can also select eligible prose
tool results against the latest user text when pruning is enabled and retrieval
is available. The user turn is not rewritten. Lossless defaults do not change;
calls with `preserve_patterns` (`preservePatterns` in Node) bypass prose selection.

For generic text, `record_select` is a reversible fallback that keeps whole
line records together and uses one reference per consecutive dropped run.
Use `compressors=["record_select"]` when sentence-level splitting is undesirable.
Record selection leaves records inline when no relevant record fits.

For grep-style `path:line[:column]:excerpt` hits, `format="search"` enables
lossless path folding. In reversible mode with a query and a store, `search_select`
protects case-sensitive literal matches anywhere in a hit and keeps error hits
before filling remaining slots by relevance. Selection keeps at most 30 hits
overall and does not add ranked
hits to a path with eight or more retained hits. If protected hits cannot fit,
more than eight error hits come from one path, or the frame does not beat the
lossless result, that result is kept. Eligible provider
tool results use the latest user query. `restore` recovers the exact original hits.

For tables, configuration files and HTML, select the compressor explicitly with
reversible fidelity and an enabled store. These options do not change the default
lossless behavior.

- `compressors=["table_select"]` ranks complete rows using the JSON row
  selector, optionally with a query. It keeps the header and emits selected
  rows from the original bytes, not from the ranking projection. Supported
  layouts are CSV and TSV with single-line fields, pipe Markdown tables and
  ASCII fixed-width tables with dashed separators. Multiline CSV records,
  duplicate column names and inconsistent widths are not selected. Limits
  are 8,192 data rows, 64 columns, 65,536 cells and 64 KiB per line.
- `compressors=["html_extract"]` is available in standard builds. It keeps original
  text spans from a main or article element,
  interleaved with retrieval references for omitted markup and surrounding
  content. It does not render the page or fetch resources. If the text cannot
  fit or the complete frame does not save tokens, extraction is skipped.
- `compressors=["config_compact"]` keeps assignments, section headers and
  inline comments in simple YAML, TOML and INI files. It can move runs of
  blank and comment lines into the store. Multiline values and unsupported
  syntax can prevent selection.

The output is a reversible text frame, **not** a file to pass to a parser.
Use `restore` for the full source, including original line endings. As with
other reversible tool results, provider requests need the retrieval tool.
Frames that would not save tokens are not adopted.

For recognized build and test logs, `log_select` keeps diagnostic lines, chained
tracebacks with their separators, and test summaries. Both legacy `npm ERR!` and
current `npm error` entries count as diagnostics. A query can keep additional
matching lines. Choose reversible fidelity with a store and a token budget,
keep ratio, query, or
`compressors=["log_select"]`. Lossless folding runs first when allowed. Selection
is skipped if it cannot keep the diagnostics or beat the lossless output. `restore`
recovers the exact original log. Eligible Chat Completions, Responses, and Messages
tool logs use the latest user query and require retrieval authorization.

For unified diffs, reversible `diff_select` preserves file and hunk headers and
keeps changed lines with up to two context lines on each side. It shows at most
16 substantive hunk bodies, with excess, recognized dependency lockfile, and
whitespace-only bodies behind retrieval references. Whitespace detection does not
imply the change is semantically inert. The result is **for review, not for
patching**: call `restore` before applying it. Malformed and unsupported
diffs stay inline. Use reversible fidelity with a store and a token budget, a
keep ratio, or `compressors=["diff_select"]`. Eligible provider tool diffs require
retrieval authorization.

With reversible JSON pruning enabled, eligible string values of at least 4 KiB
can be replaced by a retrieval reference. A prose value with a query can instead
use a nested text frame. Eligible provider tool results use the latest user text
for prose, without changing JSON row ranking. The surrounding JSON structure and
values are preserved, and `restore` recovers the exact string contents. This is
not enabled in lossless mode.

The low-level interface is `tokenfold.lowlevel` in Python and `tokenfold/lowlevel`
in Node. It offers detection, local token counting, and a versioned report reader.
The npm CLI remains independent of the native addon. A missing or incompatible
addon fails imports rather than falling back to the CLI.
