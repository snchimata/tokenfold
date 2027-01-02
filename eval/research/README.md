# Research harnesses

Nothing here is on a served compression path.

- `prompt_cache.py` measures whether a proposed output preserves a declared byte prefix and models
  repeated-input cost using caller-supplied prices. Use this before proposing a real cache API.
- `near_dedup.py` reports likely duplicate JSONL records using deterministic token-set Jaccard
  similarity. It never deletes or rewrites data.
- `toon_benchmark.py` compares compact JSON, Tokenfold, and the pinned official TOON CLI on
  caller-supplied JSON files. It reports `o200k_base` tokens (when `tiktoken` is installed),
  encoded bytes, median encode/decode latency, determinism, and value/round-trip checks across a
  versioned seven-case project corpus, including a flat projection where TOON should be strongest.
  Run it from the repository root:

  ```sh
  cargo build --release --locked -p tokenfold-cli
  npm ci --prefix eval/research
  uv run --with tiktoken python eval/research/toon_benchmark.py --require-exact \
    --manifest eval/research/toon_corpus/manifest.json \
    --tokenfold-revision "$(git rev-parse HEAD)" \
    --output target/toon_results.json
  ```

  Use Node 24 or newer. The harness verifies the local TOON CLI against the exact pin in
  `package.json` (currently 4.4.0), falling back to `npx` only when the binary is absent.
  The historical README report used 4.1.1. Keep new runs separate from that evidence.
- `provider_benchmark.py` compares Tokenfold with Headroom's default local generic-JSON API on
  the same six versioned inputs, counts both outputs with `o200k_base`, and verifies recovered
  values. Headroom remains an isolated research dependency:

  ```sh
  cargo build --release --locked -p tokenfold-cli
  uv run --python 3.12 \
    --with "headroom-ai[proxy] @ git+https://github.com/headroomlabs-ai/headroom.git@4c9c29c421224920dee682a0cb0c688c1c71e64e" \
    python eval/research/provider_benchmark.py \
    --manifest eval/research/provider_corpus/manifest.json \
    --headroom-revision 4c9c29c421224920dee682a0cb0c688c1c71e64e \
    --tokenfold-revision "$(git rev-parse HEAD)" \
    --output target/provider_results.json
  ```

  The checked-in report is the evidence used by the README comparison. This is a local API
  comparison, not a claim about either hosted proxy.
- Learned pruning experiments remain in `eval/learned/`; production integration stays blocked on
  a completed `eval/tasks/v04/HUMAN_AUDIT.md` and evaluation provenance review.

These small tools establish evidence cheaply; add embeddings, provider APIs, or a served selector
only when the deterministic baselines show a measurable gap they can close.

## Offline recorded-agent proxy scorecard

`agent_replay_scorecard.py` sends the checked-in
[Claude and Codex loopback fixtures](../../tests/fixtures/FIXTURES.md#fixture-set-testsfixturesagent-replay)
to a local proxy in their original append order, using the same compact UTF-8
serialization for both arms. The only upstream is a stdlib HTTP responder on
numeric loopback. The fixed synthetic bearer identifies a fixture; it is not a
provider credential. The harness sends no real provider requests, follows no
redirects and does not use ambient HTTP proxy settings. There is no install or
build step.

### Capture a pinned Tokenfold proxy

Use a local binary whose source revision and digest you know. Keep that
provenance with the report; a revision label cannot authenticate a build.

```sh
proxy=/absolute/path/to/tokenfold-proxy
rev=FULL_40_HEX_SOURCE_REVISION
sha=EXPECTED_64_HEX_ARTIFACT_SHA256
python3 eval/research/agent_replay_scorecard.py capture --implementation tokenfold \
  --artifact "$proxy" --revision "$rev" --sha256 "$sha" > tokenfold-replay.json
```

The capture verifies the binary SHA-256, starts it with an OS-assigned TCP
loopback port, a temporary empty config, and stateless mode with analytics and
ambient upstream proxies disabled. It does not set compression policy, cache
mode, deadline, or worker flags. Both sessions stay in one process; persistent
ledger or restart replay is a separate existing proxy integration test.

### Capture a second local proxy (optional)

The tool never downloads or launches a third-party proxy. In a **new
network namespace with only `lo`**, bring the loopback link up (for example
with `unshare --user --map-root-user --net sh`, then `ip link set lo up` when
pre-existing local tools and kernel policy permit). From **the same isolated
shell**, start the trusted, pinned comparator in the background on
`127.0.0.1:8876`, with both supported routes pointed to
`http://127.0.0.1:8877`. Use a clean temporary working/config directory,
no real credentials and no real fallback upstream. Enable no optional
compression flags; document the precise startup flags and any required
operational differences. The capture does not choose or verify the
comparator's effective configuration or bind the stated artifact to the
external process. Record that provenance separately. If the isolated setup,
the routes, or the synthetic upstream contract are not supported, report
that scope as unavailable, not a win.

After starting the comparator, run the capture (stop the comparator
afterward). For Headroom, do not probe readiness before capture: `/readyz`
checks the configured upstream. The `--wait-readyz` flag polls the external
loopback proxy for up to 30 seconds **after** the fake upstream has bound.
This gate is outside per-request timings and does not disable readiness
checks or change the compression profile. Other comparators can omit the
flag if they use a different readiness contract.

```sh
python3 eval/research/agent_replay_scorecard.py capture --implementation headroom \
  --artifact "$local_comparator" --revision "$comparator_rev" --sha256 "$comparator_sha" \
  --proxy-port 8876 --upstream-port 8877 --wait-readyz > headroom-replay.json
python3 eval/research/agent_replay_scorecard.py compare tokenfold-replay.json headroom-replay.json
```

The external capture refuses to run unless Linux reports exactly the
loopback interface. This is a guard, not sandbox setup or an attestation:
run the comparator in the same new namespace, do not hand it preopened
network connections, and stop if isolation is unavailable. The responder
accepts only the fixture routes and bounded, unchunked POSTs. Missing,
duplicate, and incompatible forwards do not count as zero bytes.

### Run the synthetic holdouts

The default `recorded` suite still uses the original Claude and Codex
loopback recordings (seven turns). Pass `--suite holdout` to **both**
`capture` commands and to `compare` to exercise a separate set of four
three-turn sessions. Their request hashes and case IDs differ from the
recorded suite, so mixing reports from the two suites is refused. Both
suites use the unchanged v1 report and their own per-session prefix guards.

| Case | Synthetic history and tool result |
| --- | --- |
| `claude-structured` | Claude Messages with a stable system/cache marker and tool schema; prettified inventory snapshots with status exceptions. |
| `claude-logs` | Claude Messages with stable system/cache metadata; repeated build diagnostics ending in one distinct error per call. |
| `codex-structured` | Responses with an explicit function catalog rather than recorded discovery turns; structured JSON job samples containing retry markers. |
| `codex-search` | Responses with an explicit function catalog; plain-text virtual code search results and distinct review symbols. |

The [holdout inputs](replay_holdouts/) are project-authored public synthetic
data for structural and prefix characterization. They use fabricated IDs,
virtual relative paths, and invented records, not real user data, credentials,
or session recordings. Retention owner: project maintainer. Approved for
sealed fixture replay only; these cases are neither independent recorded
sessions nor held-out downstream task-fidelity evidence. Compare prefix-valid
outcomes and guard failures separately; do not reuse the original suite's
Headroom observations as holdout evidence.

Managed Tokenfold reports for both recorded and holdout suites are checked
against the full forwarded digest and byte length, not just cache prefixes.
Only JSON minification inside structured tool results is permitted. The
recorded Codex timing header and MCP wrapper, logs, search matches,
exceptions, instructions and tool metadata must survive unchanged. This is
a fixture-specific integrity check, not a model accuracy test or a check of
external proxy semantics. Do not send these fixtures to live providers.

### Full request size by agent

Run `python3 eval/research/agent_replay_scorecard.py compare --suite holdout --wire tokenfold.json headroom.json`
to add `wire_by_agent` to the strict comparison. Claude and Codex are scored
separately. Each total includes every request body, including extra tools and
cache markers. Negative deltas favor the left arm. An unsuccessful or missing
forward suppresses that agent's totals; unmatched tokenizers suppress token
totals. Prefix changes remain visible and still disqualify the strict comparison.
For each comparable agent, `token_target` reports cumulative and final-turn
token deltas by pinned case. `left_wins` requires lower total tokens, a lower
sum of final-turn tokens and a strict majority of cases with fewer cumulative
tokens. Ties are not wins. The target is null if any prefix comparison fails,
a request is missing or unsuccessful, or exact tokenizers differ. A case is
one fixture, not an independently sampled workload family.

These are offline o200k_base counts, not provider billing, cache hits, or model
quality. Never use an aggregate win to offset a loss on the other agent.

### Interpret the output

The report contains input and forwarded SHA-256/UTF-8 byte counts, a fixed
response check, elapsed local round-trip time, and exact checks of the static
and earlier forwarded prefixes. No request or response payloads are written
to the report. Compare requires the same pinned request sequence and emits
left-minus-right byte deltas **only if both arms pass the entire session's
transport and prefix checks**. Failed rows remain visible. A JSON value
preserved with different wire bytes can fail this intentionally strict
prefix oracle.

Byte counts do not imply token counts. To add exact raw-body token counts,
append both flags to each capture command:

```sh
--tokenizer-cli /absolute/path/to/tokenfold \
--tokenizer-sha256 EXPECTED_64_HEX_TOKENFOLD_CLI_SHA256
```

Use the **same pinned Tokenfold CLI binary** for both arms, including when
the proxy under test is not Tokenfold. The counter runs only after all
replay timings are recorded. It measures the complete original UTF-8 bodies
verbatim via local plain-text `simulate --format text --model gpt-4o`, checking
the receipt for exact bundled `tiktoken/o200k_base` input counts. It never uses
a projected compressed count, a vendor estimate, or a provider API. Bodies
stay in memory and travel only through the local CLI's stdin; the report still
contains no payload. The optional command fails rather than adding estimates
or mismatched receipts. Reports captured without these flags remain readable
and comparable in bytes. Token deltas are withheld when the counter pins differ,
either arm lacks counts, or either arm fails the session's transport/prefix
checks. These are raw-body text tokens, not provider message accounting.

Single loopback timings include cold startup effects and are not percentiles
or production latency. Prefix equality is not a live provider cache hit. There
is no billing, downstream task quality, or overall winner assertion, and this
is not the historical generic JSON benchmark above.

```sh
python3 eval/research/test_agent_replay_scorecard.py
```

## Paired provider cache share (offline scoring only)

```sh
python3 eval/research/cache_share_scorecard.py /private/path/to/paired-usage.json
python3 eval/research/test_cache_share_scorecard.py
```

This reads an existing, sanitized usage report, not a prompt capture. It does not
run an agent, contact a provider, or authenticate the report. A passing score
is not proof of a live run. Independently verify the source receipts, named
agent versions, candidate hashes, and unmodified provider counters. Do not
mix in loopback, estimated or synthetic usage. The test fixture is synthetic.

For the 0.7.1 isolation check, run with **`--require-isolation`**. This
rejects v1 reports. Use `tokenfold.cache-share.v2` and add `namespace_sha256`
to every turn (see `isolated_fixture()`). Hash the actual stable namespace
bytes used upstream, not a session ID or a locally assigned label. The
digest must be constant within a session and unique across all 20 sessions.
If the effective namespace cannot be observed, leave the gate inconclusive.
Distinct digests cannot prove that the provider honored the namespaces.

Legacy v1 fields (see `fixture()` in the test for a complete example):

- Root: `schema` = `tokenfold.cache-share.v1`, `revision` (40 lowercase hex),
  `proxy_sha256` and `providers`. All SHA-256 fields are 64 lowercase hex.
- `providers`: `anthropic` and `openai`, each with five distinct preselected
  workload pairs. Each pair has one `direct` and one `proxy` session. Keep
  settings fixed, counterbalance run order and isolate cache namespaces so
  one arm cannot warm the other.
- Session: `source` = `live_provider`, unique `session_sha256`, `agent`,
  `agent_version`, `model` (fixed strings per provider), and `turns` (at
  least two). Include the cold turn and all subsequent turns in order.
- Turn: `input_sha256` of the same pre-routing workload in both arms,
  `prefix_sha256` of the predeclared stable bytes actually sent upstream
  (constant within the session), `response_ok` = true, and the following
  integer counters (0 through 1,000,000,000 each, matching the proxy).
  Never substitute zero for missing usage. Use the final
  provider observation once per turn, not intermediate stream snapshots.
  - OpenAI: `prompt_tokens` is total input including `cache_read_tokens`.
  - Anthropic: `prompt_tokens` is uncached input; also supply
    `cache_read_tokens` and `cache_write_tokens` (all creation tiers combined).

For each provider and arm, divide total reads by total input, including
Anthropic writes and reads. Shares are fractions; `delta_pp` is proxy minus
direct in percentage points. Exit 0 requires both unrounded differences to
be at least −2 points. Each provider must have at least one matched
workload where both arms show cache reads after the first turn. First-turn
hits or warm hits on disjoint workloads cannot establish paired reuse. Exit 1
means a miss or inconclusive reuse; exit 2 means invalid input.
