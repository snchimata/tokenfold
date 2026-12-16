# Recoverable pruning: executable pilot v1

Before any scores: one deterministic trial per synthetic workload (log query,
test diagnosis, patch localization, structured tool selection and long-context
lookup). Compare the same consumer and exact expected answer on original JSON,
native lossless JSON, pruning at keep ratio 0.35, and pruning followed by
retrieving **all** missing rows in order. No model, sampling, external service,
oracle row selection or automatic retries. The question identifies the task;
the consumer implements it, not natural-language understanding.

Every wrong or missing answer is a critical failure. Original and lossless
must both score 5/5 and preserve JSON values. Recovery must restore all JSON
values and score 5/5. Each pruning case must produce markers and use fewer
tokens than lossless. Standalone pruning must independently score 5/5;
recovery cannot erase failures. Report every failure. Runtime or store
errors invalidate the run. Even a pass is not a promotion gate: these single
examples cannot establish population quality or agent behavior. All workloads
remain pilot pending broader evidence and attributable human review.

Count exact o200k_base JSON payloads, excluding fixed questions and transport.
For recovery add the returned row values serialized as one JSON array to the
pruned context; do not credit discarded markers. No model tool-call overhead is
simulated. Measure elapsed wall time including CLI startup and consumer work,
excluding scoring and token accounting. Report the incremental retrieval time
separately. Neither one-shot timings nor startup costs estimate proxy p95.

Run from the repository root with Python 3.11+ and a locked CLI build:

    cargo build --release --locked -p tokenfold-cli
    python eval/run_pruning.py target/release/tokenfold > pruning-results.json

Additional stress cohort (declared after v1, not a replacement): repeat with
`--verbose-trace` after the binary argument. Add a collector trace to every row
of all five fixtures. Questions, consumers, thresholds and accounting stay
unchanged. Report each cohort separately, including no-op pruning.

Keep the report local. Reviewers should check each question, expected answer,
computed answer, dropped rows and recovery costs against the pinned generator.
Record reviewer identity, revision, report digest and disposition separately;
an automated score is not a review.

## Observed outcomes (not human reviewed)

Windows x86_64, CPython 3.12.14, local debug CLI SHA-256
`47889ed7f09e17ed3e7c264f65a012bebad31a8b8aa8784fc9762e54f76e2532`.
Original and lossless scored 5/5 in both cohorts. Neither cohort passed.

| Generator revision | Pruned | Failures | Full retrieval |
| --- | --- | --- | --- |
| a36619e, original | 3/5 | Patch and archive answers missing; logs, tests and tool calls did not prune | 5/5 |
| 6c2fc9a, verbose trace | 1/5 | Log, patch and archive answers missing; wallet total 103 instead of 234 | 5/5 |

All five verbose cases dropped rows. For the wallet task, lossless cost
3,680 tokens; pruning cost 2,739 plus 2,452 for recovery. Full recovery
exceeded the lossless count in every case that dropped rows. No workload
is validated for standalone pruning by these results.
