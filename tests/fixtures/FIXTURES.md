# Fixture Registry — `tests/fixtures/` and `tests/golden/`

This file is the fixture-policy approval record for this corpus. Every
fixture in `tests/fixtures/**` and `eval/tasks/**` must have: data
classification, license/source note, PII scan result, retention owner,
approval record. `eval/tasks/**` has its own record at
`eval/tasks/FIXTURES.md`; this file covers `tests/fixtures/**` plus
`tests/golden/**` (byte-exact golden fixtures, listed in
`tests/golden/MANIFEST.toml`), which are covered here for completeness even
though they sit outside the literal `tests/fixtures/**` glob.

## Fixture set: `tests/fixtures/agent-replay/`

Synthetic queue sessions recorded from Claude Code 2.1.178 and Codex CLI
0.147.0 against a loopback model and a local read-only MCP fixture. No provider
account, hosted model, or real credential was used. Each client called the
fixture queue twice. Codex also performed client-side tool discovery.

- **Data classification:** public synthetic test data.
- **License/source:** the prompt, tool, and queue rows were authored for Tokenfold.
  Recordings retain provider history shape and synthetic tool results; they
  omit client-generated system/developer text, paths, headers, and account
  metadata. Replay uses a fixed synthetic instruction and normalizes generated
  Codex item IDs. Claude's recording disabled client-managed cache markers to
  keep history append-only, and replay adds a fixed synthetic system marker.
- **PII/secret scan result:** passed. Export accepted only the synthetic prompt,
  named fixture tool, and expected queue results; fixtures were checked for
  personal paths, email addresses, and credential-shaped text.
- **Retention owner:** project maintainer.
- **Approval record:** synthetic test data for the 0.7 recorded-agent byte
  replay check; full captures were not retained.

The proxy integration test reconstructs each recorded request from the fixed
envelope and successive history additions. It checks the outgoing wire prefix,
including after a proxy restart with a different configured representation.
This is not a measurement of live cache hits. Claude's default client behavior
may move cache markers or update billing text between calls; the proxy does
not try to undo those client edits.

### Claude compaction recording (P56)

`agent-replay/claude-compaction.json` contains normalized observations from
the P56 loopback check, not the queue-session wire transcript above.

- **Data classification:** public synthetic test data.
- **License/source:** project-authored deterministic fake provider and MCP
  result; counts were observed with native Claude Code against loopback.
- **PII/secret scan result:** fixture fields are version/model labels,
  byte/token counts, and compact-boundary observations. No transcript, UUIDs,
  prompts, paths, real headers, or credentials were retained.
- **Retention owner:** project maintainer.
- **Approval record:** synthetic evidence for the specified 0.7 P56
  recorded-client acceptance check.

## Fixture set: `tests/fixtures/mode_matrix.toml`

One TOML file: the mode/ratio matrix for the four non-mandatory transforms
(`json_minify`, `schema_compaction`, `log_compaction`, `diff_compaction`).
Contains no payload text at all — only transform IDs, version strings,
booleans, and ratio numbers mirrored from `crates/tokenfold-core/src/modes.rs`.

- **Data classification:** `public`. Structural config data, not content.
- **License/source:** Authored for this project (Phase 2); mirrors the Rust
  source of truth in `modes.rs`.
- **PII/secret scan result:** N/A — no free-text or payload fields exist in
  this file's schema.
- **Retention owner:** Project maintainer.
- **Approval record:** Authored and self-approved as part of the Phase 2
  transform/pipeline bootstrap; verified in CI by
  `integration.rs::mode_matrix_fixture_mirrors_the_rust_source_of_truth`.

## Fixture set: `tests/golden/**` (see `tests/golden/MANIFEST.toml`)

8 golden input/output pairs across `json_minify` (3), `log_compaction` (2),
`schema_compaction` (1), and `diff_compaction` (1), plus the manifest itself.

- **Data classification:** `public`. All inputs are short, hand-authored
  synthetic snippets (a toy JSON object, a fake tool schema, fake log lines,
  a fake unified diff) written specifically to exercise one documented
  transform behavior each (whitespace stripping, key-order preservation,
  duplicate-line collapsing, examples-array shortening, diff hunk
  preservation). None is captured output from a real system or real user
  content.
- **License/source:** Originally authored for this project as part of the
  Phase 2 golden-test bootstrap (`crates/tokenfold-core/tests/golden.rs`).
  No external source, no third-party license implications.
- **PII/secret scan result:** None — synthetic placeholder text only. No
  real names, credentials, IPs, or identifiers.
- **Retention owner:** Project maintainer.
- **Approval record:** Authored and self-approved as part of the Phase 2
  golden-test bootstrap. Byte-exactness is enforced by
  `tests/golden/MANIFEST.toml`'s SHA-256 field and the Rust golden-test
  runner; any change to expected bytes requires a deliberate manifest update
  per the "Updating golden fixtures" note at the bottom of that file.

## Fixture set: `tests/fixtures/measurement_event_v1.json` (+ `.schema.json`)

One canonical measurement event for the provider-usage accounting contract,
plus the JSON Schema for the same shape. No payload text: counters, IDs (a
hashed session key), revisions, and states only.

- **Data classification:** `public`. Structural event data, not content.
- **License/source:** Authored for this project; mirrors
  `crates/tokenfold-core/src/measurement.rs`, which is the source of truth.
- **PII/secret scan result:** N/A — the schema has no free-text or payload
  field, and the session key is a digest rather than a caller identifier.
- **Retention owner:** Project maintainer.
- **Approval record:** Authored and self-approved with the measurement-event
  contract. Drift is rejected by
  `measurement.rs::canonical_v1_measurement_event_fixture_round_trips_without_schema_drift`,
  which requires the schema's property set to equal the fixture's key set and
  the fixture to round-trip through `MeasurementEvent` byte-for-byte.

## Fixture set: measurement events 1.1 and 1.9

`measurement_event_v1_1.json` and its strict writer schema record the additive
provider cache, reasoning, and HTTP status fields. `measurement_event_v1_9.json`
is a forward-compatibility reader fixture, not an example of current writer output.

- **Data classification:** `public`. Hand-authored structural data; no payloads.
- **License/source:** Authored for Tokenfold from the measurement contract.
- **PII/secret scan result:** None. Only synthetic IDs, counters, and state names.
- **Retention owner:** Project maintainer.
- **Approval record:** Added for Alpha 1 review. Core tests check the strict 1.1
  writer fixture and tolerate unknown additive fields in the 1.9 input.

