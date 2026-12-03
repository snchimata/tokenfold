# tokenfold-output

**Report measured and estimated output-token savings for LLM applications.**

`tokenfold-output` is a Rust library for output-token accounting alongside the
Tokenfold compression engine. It does not call a model, change output text or
infer provider billing.

```sh
cargo add tokenfold-output tokenfold-core
```

## Quick start

```rust
use tokenfold_output::estimate_output_savings;

let report = estimate_output_savings(0.25, 1_000);
assert_eq!(report.estimated_output_tokens_saved, Some(250));
assert_eq!(report.profile, "estimated");
```

## Measured vs estimated

- `measure_output_delta` compares actual baseline and shaped bytes with a supplied
  estimator and returns a signed token delta, including regressions.
- `measure_output_savings` reports savings counted from both actual outputs.
- `estimate_output_savings` projects from an input savings ratio and a baseline
  hint. It is a heuristic, not an observation of model output.

Estimator provenance distinguishes exact local counts from approximations;
neither establishes provider framing, billing or future model behavior.

## Documentation

[Rust API](https://docs.rs/tokenfold-output) · [Tokenfold overview](https://github.com/snchimata/tokenfold) · [License](https://github.com/snchimata/tokenfold/blob/main/LICENSE)
