# Compression guide

[Back to Tokenfold](../README.md) | [Configuration](configuration.md)

## How it works

| 1. Inspect | 2. Prepare | 3. Verify |
| --- | --- | --- |
| Identify the format and count the input. | Apply eligible transformations locally. | Check the output and read the receipt before forwarding. |
| `tokenfold inspect` | `tokenfold compress` | [Receipts and dashboards](../docs/observability.md) |

Core starts with lossless transformations. To preview without changing the
payload, use [observe mode](../docs/configuration.md#observe-mode). For ranking
rather than structural compression, see [Select](benchmarks/history.md#tokenfold-select).

### What the model sees

```text
// Input (conceptual illustration - 2 rows shown; small inputs like this
// pass through unchanged under the never-larger guard)
[{"id":1,"role":"admin"},{"id":2,"role":"member"}]

// Optional folded representation on larger uniform arrays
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

[Tokenfold Select](benchmarks/history.md#tokenfold-select) complements Core when query-aware group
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
see [observation compression](../docs/configuration.md#provider-observation-routes).

> [!NOTE]
> `schema_compaction` is not enabled by any preset. Unlike the default
> transforms, it truncates `examples` arrays and is not reversible.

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

### Recoverable lossy pruning

**Pilot only.** Recoverable does not mean answer-preserving. In the
[executable pruning pilot](../eval/pruning_protocol.md), a consumer summed the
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
[compression fidelity](../docs/configuration.md#compression-fidelity).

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
[`tests/fixtures/readme_metrics.json`](../tests/fixtures/readme_metrics.json)).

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

## SDK examples

To prepare a provider-shaped body in-process, name its protocol explicitly. This
changes only eligible tool text and does not send the result:

```python
from tokenfold import prepare_request

body = {"model": "gpt-4o", "messages": [{"role": "user", "content": "hello"}]}
decision = prepare_request(body, protocol="openai_chat")
assert decision.output is body  # No eligible tool text in this example.
```

### Runnable examples (Python >=3.11, Node.js >=22, Rust >=1.98)

Follow the [installation and sample output guide](../examples/README.md) for your language. Run the matching command from the repository root:

```bash
python examples/quickstart.py      # Python: prepare requests and JSON data
node examples/quickstart.mjs       # Node: prepare, preview and restore
cargo run -p tokenfold-core --example quickstart   # Rust: the embedded core API
python examples/lossy_pruning.py   # CLI: opt-in recoverable pruning, end to end
```

[`examples/quickstart.ipynb`](../examples/quickstart.ipynb) is the interactive Python tour. The historical
[0.6 notebook](../examples/quickstart-0.6.ipynb) retains the earlier fit and Select workflows.

Low-level local tools live under `tokenfold.lowlevel`:

```python
from tokenfold.lowlevel import count, detect

assert detect(b'{"answer":42}') == "json"
assert count("plain text").basis == "exact"
```

See the [Python example](../examples/sdk_fit.py) and [0.7 migration guide](../docs/sdk-migration.md).
