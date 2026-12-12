# Limitations

- **Fidelity and recovery are different.** Lossless or exactly reversible
  transforms can change the representation a model sees. Verify task success
  on held-out examples before relying on an unfamiliar representation or an
  opt-in lossy transform. A receipt or an exact decode is not a benchmark of
  model accuracy.
- **Not every workload saves money.** A reduction in local tokens does not
  guarantee lower billed cost or faster responses. Prompt cache reads and
  writes, output tokens, retries, and extra tool turns can change the result.
  Keep estimated token counts separate from provider-reported usage.
- **Large input can still cost time and memory.** Reading, parsing, recounting,
  and exact verification scale with input. Size thresholds and compression
  deadlines can skip optional work; a compression deadline is not a deadline
  for reading the request or forwarding it upstream. Measure the sizes and
  latency percentiles your workload needs instead of treating a small fixture
  as a bound for a multi-megabyte payload.
- **Select is not required for ordinary compression.** Its approved runtime
  and model artifacts are separate deployment inputs. Missing or unapproved
  Select setup does not become permission to download or to skip protected
  content.
- **Not every format is optimized.** Untouched or unsupported
  provider envelopes may pass through instead of receiving all optimizations.
  Test the actual provider, agent version, and mode you plan to use; a loopback
  transport test does not qualify the provider or its cache behavior.

See [compression deadlines and size settings](configuration.md#compression-deadline),
[security and data handling](security-model.md), and
[platform support](platform-support.md).
