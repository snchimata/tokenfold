# tokenfold-output

Compare baseline and rewritten model outputs with a local token estimator.
`measure_output_delta` returns both counts and their signed difference.
Use `measure_output_savings` for a report with estimator provenance.

If you only have an input compression ratio, `estimate_output_savings`
produces a projection, not a measurement of model output or billing.

`cargo add tokenfold-output`

[Tokenfold](https://github.com/snchimata/tokenfold) | [Documentation](https://github.com/snchimata/tokenfold/blob/main/docs/agent-handbook.md)
