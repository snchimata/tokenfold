# Tokenfold Select v3: rank whole groups against a question

Suppose a failing build produces ten stack traces. Removing repeated timestamps
helps, but the traces may still exceed your budget. Select ranks groups against
the question so the allocator can keep whole traces instead of cutting the log
at an arbitrary line. Mark essential evidence as required and group related
lines together. **Selection is lossy:** a discarded trace might contain the cause.

## Use Select on a dedicated proxy

[Set up a local worker](../../packages/tokenfold-select-runtime/README.md)
and [configure the proxy](../configuration.md) for reversible token mode.
With explicit storage consent, the proxy can rank eligible tool prose
automatically. If the worker is cold or busy, the existing planner handles
the request. This is separate from standard agent launches and the historical
model comparison below.

## Hybrid proxy replay

On eight synthetic questions with distracting passages, the experimental
INT8 proxy kept **47.2% fewer tool tokens** than the original input.
The same inputs went through both Claude Messages and Codex Responses.
We count the eight questions once, not as sixteen independent tests.

| Input to the model | Tool tokens | Haiku exact answers | Luna exact answers |
| --- | ---: | ---: | ---: |
| Original | 5,288 | 4/8 | 4/6 |
| Headroom Kompress | 2,924 | 3/8 | 3/6 |
| Tokenfold Core + Select v3 INT8 | **2,792** | **7/8** | **5/6** |

**Different policies.** Tokenfold included recovery markers and stored the
omissions locally. The cached Kompress run targeted half the words without
retrieval. Counts use `o200k_base` on tool text, not whole requests. The default
proxy did not apply Select and left these prose samples unchanged.

**Answer checks.** We replayed captured text in signed-in clients and scored
exact matches after trimming whitespace and ignoring case. For example,
"local chestnut" did not match "chestnut". Three Haiku inputs were identical
to earlier FP32 captures, so we reused their answers. Rate limits left six
complete Luna comparisons. All three variants missed the same weekday
question. These are small development samples, not a general accuracy or
speed comparison.

[Standalone model and validation notes](https://huggingface.co/snchimata/tokenfold-select-v3/blob/9ea02d77d716aa2c7e781a03975e33c669bce09b/int8/README.md)

## Headroom Kompress v2 comparison

At a 50% token cap, Select v3 kept **235 of 587 tokens** in the multi-turn
example, **49 fewer** than Kompress v2. Kompress kept fewer on code. A smaller
output measures space, not how well either model answered.

| Development example | Original | Select v3 | Reduction | Kompress v2 |
| --- | ---: | ---: | ---: | ---: |
| Multi-turn | 587 | **235** | 60.0% | 284 |
| Retrieval | 4,498 | **2,217** | 50.7% | 2,219 |
| Code | 4,411 | 2,205 | 50.0% | **2,149** |
| JSON | 1,303 | 651 | 50.0% | Refused; returned 1,303 |
| Logs | 1,103 | 503 | 54.4% | Refused; returned 1,103 |

Both pipelines had the same exact `o200k_base` cap per example. The counts
include the effect of the allocator, not just the scorer. There was one exposed
source per workload; JSON and logs shared a source population. Refusals are
inconclusive, not wins.

**Warm latency:** the historical RTX 5080 retrieval run took 139.291 ms for
Select and 201.564 ms for Kompress (30.9% less time). That was one request
each, in separate time blocks with different attention implementations,
excluding startup. An earlier multi-turn run went the other way: 69.362 vs
64.411 ms. [Full timing history](history.md#tokenfold-select-v3-benchmarks).

These [saved research results][data] are not a 0.7 proxy test. The [quality
evaluation][quality] is incomplete. Literal-answer retention results for
Select v1 do not establish v3 accuracy.

## Which path runs the model?

| Entry point | What runs in 0.7 |
| --- | --- |
| CLI compression, agent launches, default proxy, MCP and public Python / Node preparation | No Select v3 inference. Setting a budget does not install or activate a model. |
| [Dedicated proxy](../configuration.md#experimental-select-v3-ranking-on-a-dedicated-proxy) | With an approved worker, reversible token mode and storage consent, Select ranks eligible prose. |
| [Experimental CLI selection](../configuration.md#explicit-context-selection-experimental) | Caller-provided fallback scores, or a separately approved executable using the [CLI scorer contract](../../crates/tokenfold-adapters/src/select.rs). |
| [Rust runtime adapter](../../crates/tokenfold-adapters/src/select_runtime.rs) | Explicitly provisioned [Select v3 worker](../../packages/tokenfold-select-runtime/README.md). Requires Python 3.12+, a separate pinned local model bundle and approval. Its runtime config is **not** a CLI scorer config. |

To try the allocator **without weights**, save this as `context.json`:

```json
{"groups":[{"id":"failure","text":"Parser failed at line 42.\n","required":true,"fallback_score":1.0},{"id":"progress","text":"Build started. Dependencies resolved. Download completed. Tests starting.\n","required":false,"fallback_score":0.1}]}
```

```sh
tokenfold select context.json --experimental --query "Where did parsing fail?" --target-tokens 12
```

The sample keeps `Parser failed at line 42.` (19 to 7 local tokens).
Read the selection receipt on stderr. Check `used_scorer`, `fallback_reason`
and `budget_met`: the allocator can return the full input when the budget is
unreachable. This example uses declared scores, not the question, to rank groups.

[Model card and benchmark methodology][card] &middot; [Validation snapshot][validation]

[data]: https://huggingface.co/snchimata/tokenfold-select-v3/blob/317d3424d3de78c1a708c42a47a7812ab877f1a8/COMPARISON.json
[quality]: https://huggingface.co/snchimata/tokenfold-select-v3/blob/317d3424d3de78c1a708c42a47a7812ab877f1a8/QUALITY-EVAL.json
[card]: https://huggingface.co/snchimata/tokenfold-select-v3/blob/317d3424d3de78c1a708c42a47a7812ab877f1a8/README.md
[validation]: https://huggingface.co/snchimata/tokenfold-select-v3/blob/317d3424d3de78c1a708c42a47a7812ab877f1a8/VALIDATION.json
