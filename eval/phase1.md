# 0.7.1 offline rehearsal

Base: 597dc8e689943e486e38847fe2028d919341aaca. Neither O47 nor live cache
parity has passed. This is a fixture and scoring freeze, not a release
binary, approval, public holdout or evidence of provider behavior.

## Coverage by default route

Scope: balanced, JSON representation, no user overrides. Read the
[mode table](../crates/tokenfold-core/src/modes.rs) together with the
[proxy route selection](../crates/tokenfold-proxy/src/server.rs) and
[tool overrides](../crates/tokenfold-core/src/budget.rs). Enabled means
eligible, not guaranteed to run.

| Compressor | Surface | Frozen offline evidence | Isolated ContextDoctor treatment |
|---|---|---|---|
| json_minify | Standard JSON | Three golden input/output pairs | Supported; JSON, verify minified hash |
| log_field_fold | Eligible balanced command/log text | Dispatch golden pair | Supported; command, verify exposure and restoration |
| line_runs | Responses / Messages tool results | Repeated-line counts in proxy test | Not supported; require route-specific receipts |
| path_fold | Same tool routes | Dense directory groups in proxy test | Not supported; require route-specific receipts |
| terminal_cleanup | Same tool routes | Rust diagnostics, pip and progress in proxy test | Not supported; distinguish all three variants |

The last three rows use the source fixture in
`dense_counts_and_explicit_folds_restore_both_tool_routes`, not a claim
that Rust tests ran. Do not substitute the general native fold recipes.
For each unsupported treatment, require isolated replay with applied-ID
and restore checks before spending on it. Do not pool it with JSON.

Controls: json_field_fold is selectable with folded representation;
json_value_dict is a legacy golden, not selectable by the qualification
runner. Neither is a standard JSON default. Bare core policies without a
representation can differ. Scalar-array, mixed-section, search, table,
stanza, schema, lossy log/diff and selection recipes are outside these
defaults. Do not extend these results to opt-in features.

## Reproduce from repository root

```sh
python -B eval/phase1.py
python -B -m unittest discover -s eval -p 'test_accuracy.py'
python -B -m unittest discover -s eval/research -p 'test_cache_share_scorecard.py'
```

[phase1.json](phase1.json) pins fixture bytes, scoring sources, the
synthetic schedule digest and planning calculations. A mismatch stops the
check; review changed inputs rather than automatically refreshing the lock.

The rehearsal uses 2,500 synthetic IDs. Seed 71 independently shuffles task
assignment and arm priority by domain-separated digest. Each of two workers
gets 125 blocks of ten pairs, five baseline-first and five candidate-first
per block. For actual collection, freeze fresh IDs, seed, assignment and
schedule hash per compressor, dataset and model. Compare execution logs
against that schedule; the generator does not enforce worker behavior.
Keep no-ops, report exposure separately and never reuse scored samples.

With no discordant pairs the existing paired Wilson difference lower
bound is −4.784 pp at 100, −2.001 pp at 246 and −1.993 pp at 247.
247 is a boundary example, not a power calculation or balanced run size.
At 2,500 pairs × two arms × two models the estimate is 10,000 attempts
per compressor and dataset before retries. Approve the margin, expected
discordance, power, sample size, retries and spend cap before inference.

For cache evidence use [strict v2 scoring](research/README.md#paired-provider-cache-share-offline-scoring-only).
Five matched workloads per provider cannot split run order equally: assign
3:2 and reverse the majority for the other provider. Freeze order before
collection. Verify namespace provenance separately. Require proxy minus
direct share ≥ −2 pp for each provider; missing evidence is not a pass.
