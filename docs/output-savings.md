# Offline output-token holdout reports

```sh
tokenfold output-savings --from-log holdout.jsonl
# Use --from-log - to read standard input.
```

This command reports on an **externally recorded** holdout. It does not assign
an arm, steer an output, call a provider, or write state. Current Tokenfold
measurement logs describe individual attempts and do not contain an assigned
arm or a completed-conversation total, so they are not accepted by this
reader. Don't infer either field from an existing log.

The UTF-8 JSONL file starts with one header for a frozen experiment, provider,
model, assignment method, and token basis. Every following line is one
completed conversation, exactly once across both arms. For example:

```jsonl
{"kind":"tokenfold.output_holdout","schema_version":"1.0","experiment_id":"test-1","provider":"example","model":"fixed-model-version","assignment":"randomized_by_conversation","token_basis":"provider_reported_completion"}
{"conversation_key":"c-001","arm":"control","complete":true,"retries":0,"completion_tokens":400}
{"conversation_key":"t-001","arm":"treatment","complete":true,"retries":0,"completion_tokens":300}
```

Use opaque conversation keys and only include provider-reported
`completion_tokens` summed over all of a conversation's successful turns. Do
not mix provider definitions, model versions, locally counted tokens, or
visible-output estimates. Don't subtract or add separately reported reasoning
counts. This version rejects incomplete conversations, retries, duplicate
keys, mixed headers, unknown fields, and malformed records. If the source
experiment has failures, retries, or missing observations, don't drop them to
make it fit this import format. The file is limited to 8 MiB and 10,000
conversations. Assignment, completeness, comparable settings and usage
provenance are attestations from the data source; Tokenfold does not verify
them against a provider or experiment controller.

Every successful report, including `insufficient_data`, includes
`input_sha256` over the exact imported bytes. The digest binds the report to
that artifact without echoing its identifiers; it does not authenticate the
data source or validate its attestations.

The JSON report gives the observed percentage reduction in mean completion
tokens per conversation, `100 × (1 − mean(treatment) / mean(control))`.
Negative values are retained. The approximate 95% interval resamples
conversations independently within each arm (2,000 draws with a fixed,
reported seed). Use it only for independent conversations from a comparable
randomized holdout. It does not measure answer quality, cost, or causality
from observational data. Fewer than 30 conversations in either arm, a zero
control mean, or an undefined or degenerate interval yields
`insufficient_data` with no savings figure. The two-row example therefore
reports insufficient data.

The existing two-file comparison and heuristic `--ratio` mode are unchanged.
