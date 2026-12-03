# Tokenfold for Python

![Tokenfold: compress LLM context and fit more into a token budget](https://raw.githubusercontent.com/snchimata/tokenfold/main/docs/assets/banner.png)

**Fit more useful context into your LLM requests, with an explicit token budget and an inspectable receipt.**

Tokenfold is a Python SDK for offline, token-aware context fitting and compression.
Use it with text, JSON, grouped retrieval results, tool output and complete
OpenAI- or Anthropic-shaped requests. Core runs in-process using Rust; the
optional Select runtime ranks caller-defined groups when explicitly enabled.

[Quick start](#quick-start) · [JSON and compression](#json-and-compression) · [Select](#optional-tokenfold-select) · [Token accounting](#token-accounting-and-budgets) · [Ecosystem](#ecosystem) · [Documentation](#documentation)

## Why Tokenfold?

| Capability | What it does |
| --- | --- |
| Token-budget fitting | Fits a supported input to a caller-supplied input ceiling and returns a receipt. |
| Structured JSON | Renders compact JSON by default; offers an explicit reversible folded representation. |
| Select | Experimental query-aware ranking of caller-declared context groups, with per-fit consent. |
| Offline by default | Base fitting loads no model, downloads no assets and never sends a request. |
| Safety and evidence | Checked budget access, accounting provenance and protected content; no silent zero-count fallback. |

Tokenfold does not guarantee a smaller payload, a met budget, lower provider
charges or unchanged model answers. You decide whether and where to send the result.

## Quick start

Python 3.12 or newer is required. The base package needs no model or ML framework.

```sh
python -m pip install tokenfold
```

```python
from tokenfold import Data, fit

result = fit(Data({"answer": 42, "source": "example"}), target_tokens=32)
payload = result.require_met()
print(payload)                   # {"answer":42,"source":"example"}
print(result.receipt.to_json())  # accounting, outcome and warnings
```

`require_met()` returns the payload only when the budget is met with exact
accounting; otherwise it raises `BudgetUnmetError` or `BudgetIndeterminateError`.
Reserve your output-token allowance before setting the input budget. The SDK
returns data to your application; it does not call a provider.

## JSON and compression

`Data(value)` renders compact standard JSON. Opaque text stays unchanged. For
repeated structures, explicitly opt into reversible folding:

```python
import json
from tokenfold import Data, fit
from tokenfold.lowlevel import decode

records = [{"service": "checkout", "status": 200, "id": i} for i in range(10)]
result = fit(Data(records, representation="folded"), target_tokens=500)
folded = result.require_met()
assert json.loads(decode(folded.encode("utf-8"))) == records
```

Folded output is valid JSON but uses a Tokenfold-specific shape: decode it or use
a consumer verified to understand the representation. Typed JSON normalizes safe integral floats and
signed zero; folded objects may also normalize key order. Default JSON preserves
insertion order. Advanced compression, preview, decoding, retrieval and historical
compression reports live under `tokenfold.lowlevel`; fit receipts are separate.

### Example measurement

On the [bundled 30-record API-response fixture](https://github.com/snchimata/tokenfold/blob/main/examples/api_response.json),
balanced low-level structural compression saved **63.9% of locally counted `o200k_base`
tokens** while preserving the JSON value. This is one fixture, not a universal
savings or downstream-answer guarantee. See the [measurements and limitations](https://github.com/snchimata/tokenfold#benchmark-highlights)
and [fixture manifest](https://github.com/snchimata/tokenfold/blob/main/tests/fixtures/readme_metrics.json).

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

## Optional Tokenfold Select

Select is an **experimental, unqualified** query-aware scorer for whole groups.
It requires a separately acquired model, an explicitly approved local runtime,
and `allow_selection=True` on each fit. It is never enabled by annotations alone.
Required groups and the query are retained; group related content together when
it must remain together. A scorer failure or unmet budget is not a quality claim.

```sh
python -m pip install 'tokenfold[select]'
```

The extra installs a compatible lightweight `tokenfold-select-runtime` 0.6.x;
it does **not** install the model or ML dependencies. Follow the
[provisioning guide](https://github.com/snchimata/tokenfold/blob/main/docs/sdk-migration.md#explicit-select-provisioning-and-consent)
to create an approved configuration, then opt in:

```python
from tokenfold import Context, Group, SelectRuntime, Tokenfold

context = Context("Which port does payments use?", [
    Group("instructions", "Use only the supplied evidence.", required=True),
    Group("payments", "The payments service listens on port 8443."),
    Group("notes", "Unrelated planning notes. " * 40),
])
with Tokenfold(select=SelectRuntime("/absolute/select-runtime.json", experimental=True)) as client:
    result = client.fit(context, target_tokens=80, allow_selection=True)
    print(result.receipt.to_json())
    payload = result.require_met()
```

This example requires the separately provisioned runtime. Selection results and
answer quality are not guaranteed; already-fitting inputs do not start the scorer.
Changing approved runtime bytes requires reapproval.

## Token accounting and budgets

The default `o200k_base` count is exact for rendered text, **not** provider framing
or billing. Complete `Request.openai(...)` and `Request.anthropic(...)` inputs need
a caller-supplied whole-request counter for exact accounting. The optional
`ProviderCounter.openai(model="gpt-4o-2024-08-06")` is a historical local estimate,
not a model-availability or billing claim. An in-budget estimate is accepted only
with explicit `budget_mode="best_effort"` and `require_fit()`; its status remains
indeterminate. Unsupported shapes return unavailable, not zero.

Reusable clients support `with`, `async with` and `afit()`. Custom counters must
be deterministic and concurrency-safe; blocking callbacks cannot be forcibly
preempted, so whole-call and close deadlines are not guaranteed. Some long valid
inputs may raise `AccountingError` from the pinned tokenizer; there is no
heuristic fallback.

## Ecosystem

| Surface | Start here |
| --- | --- |
| Python SDK | `python -m pip install tokenfold` |
| TypeScript / Node.js | `npm install tokenfold` |
| CLI, MCP and files | `cargo install tokenfold-cli` or the npm package |
| Rust libraries | `cargo add tokenfold-core` |
| Optional Select runtime | `python -m pip install tokenfold-select-runtime` |

Prebuilt Python wheels cover Linux GNU x64/arm64, macOS x64/arm64 and Windows x64.
The CLI and proxy are separate interfaces; the Python SDK does not require them.

## Documentation

- [Full README, benchmarks and examples](https://github.com/snchimata/tokenfold)
- [SDK migration, provider counters and Select setup](https://github.com/snchimata/tokenfold/blob/main/docs/sdk-migration.md)
- [Python examples](https://github.com/snchimata/tokenfold/tree/main/examples)
- [Changelog](https://github.com/snchimata/tokenfold/blob/main/CHANGELOG.md) · [Apache-2.0 license](https://github.com/snchimata/tokenfold/blob/main/LICENSE)
