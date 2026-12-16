# Benchmark archive: structural compression and Select

[Back to Tokenfold](../../README.md) | [0.7 proxy comparison](0.7-comparison.md)

<details>
<summary><strong>Historical terminal demo: the 0.6 Python API</strong></summary>

![Terminal demo: historical 0.6 Python fit() code and verified 2,366 to 1,376 token savings on the first fixture.](https://raw.githubusercontent.com/snchimata/tokenfold/a5aafaf9fb48047ed03e42e9cc379de49118b25d/docs/assets/tokenfold-demo.gif)

</details>

## Tokenfold Select

**When structure ends, rank what matters.** [Tokenfold Select v3][tokenfold-select]
is an experimental Apache-2.0, 149.6M-parameter joint-group Ettin scorer.
By default, Core remains model-free and neither loads nor invokes Select. The historical 0.6
workflow uses the separate [tokenfold-select-runtime](../../packages/tokenfold-select-runtime/README.md)
and requires explicit CPU/FP32 or CUDA/BF16 setup and client consent. The current
[dedicated proxy](../configuration.md#experimental-select-v3-ranking-on-a-dedicated-proxy)
also supports an optional INT8 CPU worker. See the
[0.6 instructions](../../docs/sdk-migration-0.6.md#explicit-select-provisioning-and-consent)
to reproduce that workflow and the [benchmark notes](#tokenfold-select-v3-benchmarks)
for its qualification limits.

## Benchmark highlights

The 0.7 CLI counted **3,812 tokens before and 2,366 after** with `o200k_base`.
An already compact file may save nothing. [Check the fixture and measurement manifest](../../tests/fixtures/readme_metrics.json).

Saved fixture results, not universal savings or downstream quality guarantees:

| Scope | Measured result | Limits and evidence |
| --- | --- | --- |
| 0.7 native JSON default | **37.9% fewer local tokens** | 30-record API response, 3,812 -> 2,366; whitespace only, no decode needed |
| 0.6 structural compression (historical) | **63.9% on the API response, lossless** | Legacy folding, not the 0.7 JSON default; exact JSON-value recovery |
| 0.6 Core vs. Headroom (historical) | **6/6 fixture wins**, 13,071 -> 8,715 tokens (**33.3% saved**) | Saved 0.6 generic-JSON paths; Tokenfold recovered 6/6 exactly, Headroom matched 4/6 |
| 0.6 Tokenfold JSON vs. TOON 4.1.1 (historical) | **7/7 fixture wins**, 12,776 vs. 14,841 tokens | 13.9% fewer tokens than TOON in this corpus; both paths round-trip |
| Opt-in, recoverable pruning | **Up to 96.3% fewer tokens (showcase)** | A 100-row heterogeneous feed; omitted rows stored behind local `$tf_ref` handles, not lossless inline compression |

These structural counts use exact `o200k_base` accounting. Inputs and provenance
live in [the metric manifest](../../tests/fixtures/readme_metrics.json); see
[full comparisons and methods](#measured-results) and the
[pruning showcase](../compression-guide.md#recoverable-lossy-pruning). Under the 0.6 low-level default,
the bundled 30-record API response fell from 3,812 to 1,376 tokens, a **63.9% reduction**.


<details>
<summary><strong>Measurement history and reproduction rules</strong></summary>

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

</details>

## Measured results

<details>
<summary><strong>Answer diagnostics and per-fixture lossless counts</strong></summary>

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
See the [full method, failures and limits](../../docs/sdk-benchmarks-0.6.0.md),
[frozen prompts and oracles](../../eval/research/sdk_quality_corpus.json), and
[all-attempt results](../../eval/research/sdk_quality_results.json).

### Lossless corpus counts

Historical 0.6 `o200k_base` counts, original input versus lossless output
across the six-fixture Headroom corpus. This used the old folding default,
not the native 0.7 JSON default:

<div align="center">
  <img src="../assets/Chart.png" alt="Exact tokens: original input vs. Tokenfold lossless output across the six-fixture Headroom corpus" width="80%" />
</div>

<div align="center"><sub>Original input vs. Tokenfold lossless output, exact o200k_base token counts</sub></div>

</details>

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
See the [checked-in report](../../eval/research/provider_results.json),
[corpus](../../eval/research/provider_corpus/manifest.json), and
[reproduction command](../../eval/research/README.md).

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
both tools. See the [checked-in TOON report](../../eval/research/toon_results.json)
and [reproduction command](../../eval/research/README.md).

</details>

<br />

<details>
<summary><strong>Experimental Select results and benchmark commands</strong></summary>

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
[metric manifest](../../tests/fixtures/readme_metrics.json); Core CI does not reproduce them.

See the [Select v1 model card][tokenfold-select-v1] for its setup, evaluation,
training data, and limitations.

</details>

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

</details>

[tokenfold-select]: https://huggingface.co/snchimata/tokenfold-select-v3
[tokenfold-select-v1]: https://huggingface.co/snchimata/tokenfold-select
