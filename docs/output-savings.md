# Offline output-token holdout reports

```sh
tokenfold output-savings --from-log holdout.jsonl
# Use --from-log - to read standard input.
```

## Assigning conversations in the proxy

Output steering is off by default. To test it, run a dedicated local proxy
with `--output-steering 2 --output-holdout 0.5`, or configure:

```toml
[steering]
level = 2
holdout = 0.5
```

Send a unique opaque `X-TokenFold-Session-Id` on every turn. For eligible
Chat Completions, Responses and Anthropic Messages requests the proxy pins
a fixed style instruction (levels 1–4, increasingly concise) and assigns the
conversation to control or treatment. The holdout is the control fraction
from 0 through 1, default 0. Control gets no style instruction. Treatment
changes the prompt, may increase input costs and can change answer quality.
No automatic model evaluation or savings claim is made.
When receipt storage is enabled, a steering-only edit records lossy fidelity
and estimated input counts, not output savings. In the local analytics ledger,
`compressed` also covers edits that add steering instructions or automatic
cache controls. It does not imply positive savings.

Look for `X-TokenFold-Output-Steering: v1:2:treatment` or `v1:2:control`
and the corresponding attempt policy revision. Missing or ambiguous session
IDs, structured output, protected content, bypass, deadlines and unsupported
shapes can skip steering. Do not count an unlabeled attempt as control.
Steering requires stateful operation and conflicts with explicit fidelity,
frozen prefixes, observe-only, disabled compression and envelope minification.
Use a new ID per experiment. The private data directory holds up to 10,000
route-scoped hashed session pins in `steering/pins.v1`; one proxy owns the
file at a time. Existing pins keep their assignment and level across restarts.
Unsupported shapes do not reserve a pin. New assignments fail closed at capacity. Use a fresh data directory for a
new experiment, not a reset during a conversation. Keep settings and
upstream fixed for the experiment. Disabling steering stops injection.

## Measuring a completed experiment

This command reports on an **externally recorded** holdout. It does not assign
an arm, steer an output, call a provider, or write state. Current Tokenfold
measurement logs describe individual attempts and do not contain a completed-conversation
total, so they are not accepted by this reader. Do not infer completion from
an attempt log.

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
