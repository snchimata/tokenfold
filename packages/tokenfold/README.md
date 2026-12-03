# tokenfold for Node.js

**Fit more LLM context into an input token budget, with an inspectable receipt.**

Tokenfold is a TypeScript and Node.js SDK for token-aware LLM context fitting,
JSON compression, grouped retrieval results and provider-shaped requests. Fit
text, structured data or a complete provider request to an input token ceiling.
The primary SDK runs Rust in-process through Node-API; it never spawns a CLI,
downloads a model, sends a request or requires Python for Core fitting.

[Quick start](#quick-start) · [Inputs and receipts](#inputs-and-receipts) · [Token accounting](#token-accounting-and-budgets) · [Select](#optional-tokenfold-select) · [CLI utilities](#cli-utilities) · [Documentation](#documentation)

## Quick start

Node.js 22 or newer is required. Install the package with its optional platform
dependencies enabled:

```sh
npm install tokenfold
```

```ts
import { fit } from "tokenfold";

const result = await fit({ kind: "json_data", value: { answer: 42, source: "example" } }, { targetTokens: 32 });
console.log(result.requireMet());
console.log(result.receipt.toJSON());
```

`requireMet()` returns the payload only when the exact budget is met; otherwise
it throws a budget error with the receipt. Fitting never sends a provider request.

## Inputs and receipts

Use caller-defined groups to organize retrieval, tool output or other context:

```ts
import { fit, type Context } from "tokenfold";

const context: Context = {
  kind: "context",
  query: "Which record answers the question?",
  groups: [
    { id: "instructions", content: "Preserve quoted evidence.", required: true },
    { id: "evidence", content: { kind: "json_data", value: { answer: 42 } } },
  ],
};
const result = await fit(context, { targetTokens: 800 });
const text: string = result.requireMet(); // throws if not exactly within the ceiling
console.log(result.receipt.accounting.counterId, result.tokensSaved);
```

Inputs are plain discriminated objects, including nested groups; no wrapper classes
or manual payload unwrapping are needed. `kind: "json_data"` renders compact JSON
(or explicitly reversible `representation: "folded"`). Provider inputs use
`kind: "openai_chat"` or `"anthropic_messages"` with a full `payload` object.
Text/Data/Context infer string results; provider inputs infer JSON-object results.
Inputs are snapshotted at fit admission. Results have defensive payload snapshots,
readonly camelCase receipt views, and canonical snake_case-only `receipt.toJSON()` /
`Receipt.fromJSON(value)` wire objects. Structured folding uses a valid JSON
representation with a Tokenfold-specific shape; decode it before passing it to
a consumer that expects the original JSON value.

### Example measurement

On the [bundled 30-record API-response fixture](https://github.com/snchimata/tokenfold/blob/main/examples/api_response.json),
balanced Core compression saved **63.9% of locally counted `o200k_base` tokens**
while preserving the JSON value. This is one fixture, not a prediction of SDK fit
savings, provider charges or model-answer quality. See the [benchmark details](https://github.com/snchimata/tokenfold#benchmark-highlights).

### Downstream answer correctness

In a follow-up on four exposed tasks with two attempts each using one hosted model,
we compared the same questions and exact-answer checks across three JSON representations:

| Representation | Correct answers | Provider-reported prompt tokens |
| --- | ---: | ---: |
| Compact JSON | 8/8 | 24,496 |
| Original fold (dictionary where applicable) | 6/8 | 16,600 |
| Column-only fold (values inline) | **8/8** | **17,784** |

Column-only folding matched the compact baseline's 8/8 answers with **27.4%** fewer
provider-reported prompt tokens. It used a custom CLI configuration, **not the SDK default**.
These are eight attempts on four known tasks, not eight independent tasks or a
general accuracy guarantee. Provider prompt tokens include the full messages and
are not billing savings. The original fold's two incorrect answers are retained
in the [method, results and reproduction details](https://github.com/snchimata/tokenfold/blob/main/docs/sdk-benchmarks-0.6.0.md#column-only-folding-follow-up-2026-11-30).

## Token accounting and budgets

The default bundled `o200k_base` encoding is exact for rendered text, not provider
framing. `EncodingCounter("cl100k_base")` is also available. Custom counters have
`id` and `count({format,payload,scope})`, returning `{tokens,basis}` or a Promise;
`basis` is `exact`, `estimated` or `unavailable` (which requires `tokens: null`).
Counters must be deterministic and support concurrent calls. Exceptions become
sanitized `AccountingError`, never zero counts.

`ProviderCounter.openai({model: "gpt-4o-2024-08-06"})` is a versioned **local estimate**
for supported text chat, not billing evidence. Use per-fit `budgetMode: "best_effort"`
and `requireFit()` to accept an in-budget estimate. Its status stays `indeterminate`;
`requireMet()` still rejects it. Unsupported provider shapes report unavailable.
Reserve output tokens yourself before setting `targetTokens`; zero is valid.

## Optional Tokenfold Select

For optional experimental selection, create a reusable client with explicit local
approval; annotation alone never permits dropping groups:

```ts
import { Tokenfold, type Context } from "tokenfold";

const context: Context = {
  kind: "context",
  query: "Which port does payments use?",
  groups: [
    { id: "instructions", content: "Use only the supplied evidence.", required: true },
    { id: "payments", content: "The payments service listens on port 8443." },
    { id: "notes", content: "Unrelated planning notes. ".repeat(40) },
  ],
};
const client = new Tokenfold({
  select: { config: "/absolute/select-runtime.json", experimental: true },
  maxPendingScores: 32,
  scoreWaitTimeoutMs: 5000,
});
try {
  const result = await client.fit(context, {
    targetTokens: 800, allowSelection: true, signal: new AbortController().signal,
  });
  console.log(result.payload, result.groupsDropped);
} finally {
  await client.close();
}
```

Select requires separately provisioning the maintained `tokenfold-select-runtime`
Python worker and acquiring its pinned model; base Node installs do neither.
The scorer remains **unqualified**. Native scorer waiting does not occupy Core/libuv
workers; only the bounded scorer queue can raise `BusyError`. `warmup()` is explicit,
`close()` is idempotent and reaps owned workers, and later fits raise `ClosedError`.
An AbortSignal cancels running native work at its checkpoints, not just queued work.
Already-running application counters cannot be forcibly interrupted; cancellation
and close wait for those callbacks. Always close reusable clients explicitly.

Provider `groups: [{id,indices,required?}]` annotate contiguous whole-message ranges.
Record indices while assembling the final messages array; do not infer them from
message contents. Unlisted/protected messages remain required; system/developer,
latest-user and tool/multimodal safety constraints are checked natively. Initial
selection is text-only and cannot establish semantic correctness.

## Platforms and installation

The Node >=22 prebuilt-addon target matrix is Linux GNU x64/arm64, macOS x64/arm64
and Windows x64. No browser/musl addon support is claimed. Install optional dependencies;
a missing or mismatched native addon raises `InstallationError` with no global-binary
fallback. The five `@tokenfold/native-*` packages are separate from CLI packages.
For a source checkout: `npm ci`, `npm run build:native`, then `npm test` (set
`TOKENFOLD_TEST_BINARY` to a built CLI for legacy CLI tests). Fake-worker tests use
`TOKENFOLD_TEST_PYTHON`; full installed-Python parity also uses
`TOKENFOLD_TEST_PARITY_PYTHON`. Neither is needed to use native Core.

## CLI utilities

The previous binary/run and compression utilities now live at `tokenfold/cli`. They retain their separate CLI packages and receipt family.

```sh
npm install tokenfold
```

```ts
import { compress, decode, inspect } from "tokenfold/cli";

const input = new TextEncoder().encode('{"items":[1,2,3]}');
const receipt = await inspect(input, { format: "json", preset: "balanced" });
const { payload, report, text } = await compress(input, {
  format: "json",
  preset: "balanced",
});
```

Payloads are `Uint8Array`; the `text` convenience getter decodes UTF-8 strictly.
`inspect` returns only the side-effect-free receipt.

`parseReport(jsonOrBytes)` reads archived v1 and current v2 receipts. It preserves the
source schema version, normalizes v1 `mode` to `preset`, and leaves unavailable sections
as `null`. Unknown versions and invalid required top-level fields raise
`TokenFoldProcessError` with `code: "invalid_report"`; this is not recursive JSON Schema
validation. `compress` and `inspect` use the same versioned reader.

Recoverable pruning is explicit and generic-JSON-only:

```ts
import { compress, decode, retrieve } from "tokenfold/cli";

const feed = new TextEncoder().encode(JSON.stringify({
  items: Array.from({ length: 50 }, (_, i) => ({ id: i, message: `Routine event ${i} `.repeat(80) })),
}));
const result = await compress(feed, {
  format: "json",
  targetTokens: 2_000,
  pruning: {
    keepRatio: 0.05,
    retrievalStore: ".tokenfold/retrieve",
  },
});
const json = new TextDecoder().decode(await decode(result.payload));
const items = (JSON.parse(json) as { items: Array<Record<string, unknown>> }).items;
const marker = items.find((item) => item.$tf_ref);
if (marker) {
  const original = await retrieve(marker, { retrievalStore: ".tokenfold/retrieve" });
  console.log(original);
}
```

Explicit TOON output is verified before emission and restored with `decode`:

```ts
import { compress, decode } from "tokenfold/cli";

const input = new TextEncoder().encode('{"items":[1,2,3]}');
const encoded = await compress(input, { format: "json", encoding: "toon" });
const jsonBytes = await decode(encoded.payload, { from: "toon" });
```

Requires Node.js 22 or newer. The matching native CLI is installed through an
optional platform package; set `TOKENFOLD_BINARY_PATH` to use a custom binary.

Default JSON preserves insertion order; explicit folded JSON may normalize per-object
key order. Safe integral floats and signed zero normalize lexically; opaque text is
byte-preserved. Some long valid inputs cause typed AccountingError from the pinned
tokenizer, possibly with a native panic diagnostic; there is no heuristic/zero fallback.
## Documentation

See the [full README and fixture-backed benchmarks](https://github.com/snchimata/tokenfold),
[TypeScript examples](https://github.com/snchimata/tokenfold/tree/main/examples), and
[migration guide](https://github.com/snchimata/tokenfold/blob/main/docs/sdk-migration.md)
for explicit provisioning, construction-time sidecar groups, and accounting limits.
Tokenfold does not promise a particular token reduction, provider bill, or model
answer quality. Licensed under [Apache-2.0](https://github.com/snchimata/tokenfold/blob/main/LICENSE).
