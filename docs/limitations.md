# Limitations

- **No shared Redis state.** Keep [session affinity](deployment.md#multiple-replicas-and-session-affinity)
  for requests that rely on a replica's history or stored originals.
- **No transparent TLS interception.** Use an [explicit authenticated gateway](security-model.md#explicit-gateway-not-tls-interception)
  or leave the client direct. Bedrock signing belongs in the client SDK or
  [your signing gateway](deployment.md#bedrock-through-a-signing-gateway).
- **No cc-switch reconciliation.** Tokenfold does not poll or rewrite a
  separate profile manager's settings. For a single Claude session, inspect
  `tokenfold launch claude --dry-run`, then use `tokenfold launch claude`
  without project settings. The normal route is scoped to the child process.
  Don't switch providers mid-session; exit, select the intended profile,
  check the new route and relaunch. A preview is not proof of forwarding.
- **Fidelity and recovery are different.** Lossless or exactly reversible
  transforms can change the representation a model sees. Verify task success
  on held-out examples before relying on an unfamiliar representation or an
  opt-in lossy transform. A receipt or an exact decode is not a benchmark of
  model accuracy.
- **Not every workload saves money.** A reduction in local tokens does not
  guarantee lower billed cost or faster responses. Prompt cache reads and
  writes, output tokens, retries, and extra tool turns can change the result.
  Keep estimated token counts separate from provider-reported usage.
- **Large JSON can add latency even when the result is smaller.** Parsing,
  serializing, recounting tokens and verifying recovery can require multiple
  passes over a multi-megabyte document. A compression deadline can skip
  optional work, but does not bound reading, mandatory checks or upstream
  time. Compare median and p95 latency with and without compression on the
  same payload sizes; keep cold runs separate from repeated requests.
- **A local spend budget is not a billing ceiling.** It resets on restart
  and does not coordinate replicas. Output usage arrives after admission,
  so even a single response can exceed the balance. Use provider-side limits
  for a hard cap. See [pricing and incomplete usage](configuration.md#process-local-spend-budget).
- **An exact response cache hit is not a fresh sample.** The optional
  [local cache](configuration.md#exact-response-cache) replays the original
  answer and usage without contacting the provider. It cannot detect upstream
  credential revocation on a hit. Leave it off where each request needs
  fresh authorization. The 60-second reuse limit is not a deletion deadline:
  expired entries are removed on subsequent lookups.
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
