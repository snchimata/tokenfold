# 0.7.1 Phase 2 — BoolQ accuracy validation

## Free-only study

The approved study tests one compressor on one model. It does not authorize
the paid proposal below or establish accuracy across all compressors (O47).

Both samples use the Google BoolQ validation split at revision
`35b264d03638db9f4ce671b711558bf7ff0f80d5`. We froze the inputs before the
version bump using a local Tokenfold 0.7.0 build (SHA-256
`558fe3ee01e91f300e930865457d194037899487cb9076648b66340d6ceee732`).
The model receives the saved JSON, not output from a newly built binary.

**Pilot:** We paired each of 250 questions from the Google BoolQ validation
split with its original and minified JSON context. Tokenfold ran
`tokenfold compress - --compressors json_minify --format json`. Both arms
used `nvidia/nemotron-3.5-lightning:free` via OpenRouter, temperature 0 and
a 4,096-token completion limit. We scored answers against local labels.
Each arm had two invalid answers, counted as incorrect.

Minification changed six incorrect answers to correct and five correct
answers to incorrect: (6 − 5) / 250 = +0.4 percentage points. The
[paired interval](accuracy.py) was −4.13 to +4.92 points. Its lower bound
missed the −2 point threshold. See the [accuracy and token counts](../README.md#does-a-shorter-prompt-preserve-accuracy).

**Follow-up:** The pilot informed the sample size, so its results are not
pooled with the 2,200 fresh pairs. The follow-up excludes all 250 pilot
questions and the 14 earlier calibration questions. We screened 2,833
prefiltered candidates for prior exposure, shared passage spans and similar
questions. We selected the first eligible item from each of the first 2,200
of 2,248 eligible groups in input order. Text overlap is a proxy for shared
sources, not proof of independence or a random sample of all BoolQ questions.

One worker used `accuracy.balanced_schedule` with seed 71. Each of 220
blocks contains five original-first pairs and five minified-first pairs.
The collector waits at least 16 seconds between requests and pauses when
free quota is unavailable. Retries use the same input and order, with at
most two retries per request and 50 extra attempts across the run.

Score only after verifying all 4,400 unique zero-cost receipts. Count invalid
and truncated responses as incorrect. Compare the unrounded lower bound
with −0.02, not the point estimate. No follow-up result is reported here.

**Offline compatibility check:** We ran the same command on all 2,200
original inputs with the Windows 0.7.1 debug build. Every compressed output
matched the frozen JSON byte for byte, and all original and compressed token
counts matched. This checks the inputs to the study, not answer accuracy
or the behavior of other compressors.

## Historical proposal: two models and cache measurement

**Not approved for execution or spending.** The two-model design below
requires 2,500 fresh groups. Even before the follow-up, only 2,248 passed
screening. A new study would need a different sample or design and separate
approval. Do not reuse the follow-up cases. The cache study remains on hold.
The [offline rehearsal](phase1.md) is not a live manifest.

### Original budget proposal

The proposal budgeted **up to USD 25** for one JSON study, not all five
compressors, plus a separate USD 5 proposal for cache collection.
The current authorized amount is **USD 0**. Do not treat subscription
access, free quota or this document as permission to run.

| Scope | Maximum requests | Proposed ceiling | Readiness |
|---|---:|---:|---|
| A. JSON minification, BoolQ, two models | 10,000 | $25 | Conditional on preflight below |
| B. Cache, two providers | 60 | $5 | Hold for independently verifiable namespaces |
| Other four compressor studies | 0 authorized | $0 | Hold for corpora and exposure checks |

If all five eventually used the same design, the planning envelope would
be 50,000 accuracy requests and $125, plus B. This is not a funding request
or a prediction for longer inputs. One model halves A's requests but cannot
satisfy the two-model decision. No automatic transfer of unused budget.

### Cost basis and stops

Illustrative ceilings, **not current prices**: $2 per million input tokens
and $10 per million output tokens. Count full billed contexts, including
system prompts, reasoning and tool overhead, not just document tokens.

* A: 10,000 × (1,000 input + 32 output maximum) = 10M input and
  320k output, or $23.20 at those rates. The $1.80 remainder is not a
  retry allowance.
* B: 60 × (32,000 input + 128 output maximum) = 1.92M input and
  7,680 output, or $3.9168 before cache-write premiums and fees.
  Assume no cache savings. Include actual write charges in the cap.

Before approval to execute, verify account terms, actual rates, taxes,
quota and hard token controls per route. Reprice each request at its
worst case including fees. Reserve concurrent requests before dispatch;
stop before any request would exceed a request, token or dollar limit.
If cost or maximum context cannot be bounded, **do not start**. Re-propose
rather than truncate, drop expensive items or switch endpoints.

## A. Paired accuracy

1. **Scope.** Identity vs default JSON minification only. Proposed model
   pins from local run 238: `gpt-5.6-luna` and
   `claude-haiku-4-5-20251001`. Verify exact returned IDs and availability;
   no aliases, routing fallbacks, tools, persisted sessions or shared history.
   Use identical settings across arms, temperature zero where supported,
   and freeze any provider-specific settings before collection.
2. **Sampling.** Re-audit the 2,500 unscored BoolQ validation candidates
   from local preflight 239 (recorded input SHA-256
   `afbeed39d965bfd7a5d88dd9afa95313e9e42912d0e5ce4b2450fd066d19648a`).
   Check rights, retired IDs, duplicate questions and shared passage/source
   clusters. Require 2,500 independent eligible units, one per cluster;
   otherwise stop and redesign. Rebuild both arms against the final candidate,
   verify parsed equality, applied ID, payload hashes and no unrelated changes.
   Require all planned treatments active at preflight. Retain any unexpected
   no-ops in the results and withhold qualification if exposure fails.
3. **Assignment.** Use the same items on both models. Run
   `accuracy.balanced_schedule` with seed 71, two workers and blocks of ten
   per model (five original-first, five compressed-first per worker/block).
   Use real IDs, not the rehearsal digest. Freeze the generated schedule
   and compare actual worker, time block and order to it. One independent
   single-turn request per arm. No interim efficacy looks or optional stopping.
4. **Scoring.** Freeze an identical yes/no instruction and reference labels
   outside the payload. Trim whitespace and lowercase; accept only the exact
   reference word. Invalid answers, refusals and truncated answers count as
   incorrect. Missing receipts, transport failures, rate limits, pin drift
   or schedule violations stop the run as incomplete. Zero automatic retries,
   replacements or post-hoc exclusions. Preserve failures and charged attempts.
5. **Decision.** For each model separately report baseline and candidate
   accuracy, gains, losses, no-ops, order breakdown and nominal paired 95%
   Wilson-difference interval from [accuracy.py](accuracy.py). Require the
   unrounded lower endpoint ≥ −0.02 on **both** models and complete evidence.
   A crossing interval is inconclusive; an upper endpoint below −0.02
   indicates degradation beyond the margin. Neither qualifies. No pooling,
   superiority claims or simultaneous interval claims. A global pass requires
   every predeclared contrast to pass; JSON alone cannot close O47.

### Why 2,500 pairs per model?

Target ≥90% power per model at zero true difference and 4% discordance.
Run 238 had one gain and one loss per 50 BoolQ pairs on each model. That
small retired sample informs planning only; it does not establish the rate.

| Pairs/model | 2% discordance | 4% | 6% | 8% |
|---:|---:|---:|---:|---:|
| 1,000 | 86.4% | 49.1% | 28.4% | 18.7% |
| 2,500 | 100.0% | 96.5% | 82.3% | 66.2% |

Offline Monte Carlo, rounded to 0.1 point (100.0% is rounded, not certainty).
Reproduce from `eval/` with Python 3.12, resetting the seed per cell:

```python
from random import Random
from accuracy import delta_interval

for n in (1000, 2500):
    for d in (0.02, 0.04, 0.06, 0.08):
        rng = Random(71)
        passed = 0
        for _ in range(50_000):
            k = rng.binomialvariate(n, d)
            gains = rng.binomialvariate(k, 0.5)
            passed += delta_interval(gains, k - gains, n)[0] >= -0.02
        print(n, d, passed / 500)
```

Independent items assumed. This is not joint power or a guarantee. Do not
expand the sample after seeing answers. The 247-pair zero-discordance
boundary in Phase 1 is not a powered alternative.

## B. Provider cache — separate decision

For each of OpenAI Responses and Anthropic Messages, freeze five distinct
matched workloads. Each direct/proxy pair has two isolated sessions of
three turns each (cold, warm, warm). Same model, inputs, agent version,
timing and cache settings within a pair. Randomize order with seed 71,
three direct-first for OpenAI and two for Anthropic. Retain all turns.
Verify stable, distinct effective namespaces from upstream evidence, not
just session IDs. Reject cross-warming, missing usage or unverified isolation.

Use [strict v2 scoring](research/README.md#paired-provider-cache-share-offline-scoring-only)
with `--require-isolation`. Compare summed cache reads divided by summed
input per arm, including cold turns. Each provider independently needs a
passing score with proxy minus direct ≥ −2 percentage points and paired
warm hits. Five pairs are a release check, not a population estimate.
Apply A's no-retry, evidence and budget stop rules.

## Before any execution

Return for explicit approval with final revision and binary hashes, dataset
and settings digests, verifier, model/provider and client pins, schedules,
privacy review, worst-case quote and enforceable limits. The existing
ContextDoctor OpenRouter adapter is free-only; do not relax it or assume
that it can run these models. Require an approved compatible collector.
Keep raw receipts private. No live approval file is created by this proposal.

For log_field_fold first freeze a fresh public log task set with independent
labels and round-trip checks. For line_runs, path_fold and terminal_cleanup
also demonstrate isolated proxy exposure and restoration per variant.
Submit each design separately; none inherits the BoolQ power assumptions.
