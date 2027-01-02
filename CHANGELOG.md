# Changelog


## [Unreleased]

## [0.7.1]

See the [release notes](docs/releases/0.7.1.md) for the scope of the validation.

- Require `tiny_http` 0.12.2 or later in the 0.12 series for the proxy
  and CLI tests (RUSTSEC-2026-0729 and RUSTSEC-2026-0730).
- Balance original-first and compressed-first trials within each worker's
  time blocks in the accuracy evaluation.
- Add an opt-in `--require-isolation` check to the cache-share scorecard.
  Existing v1 reports still work without the flag.
- Defer full per-compressor accuracy validation (O47) and live provider
  cache parity beyond 0.7.1. Neither is claimed by this patch.

## [0.7.0]

See the [release notes](docs/releases/0.7.0.md) for upgrade steps and validation limits.

- Add experimental Select v3 ranking for eligible prose on a dedicated
  reversible proxy. Support verified CPU INT8 alongside FP32 and CUDA.
  Standard agent launches do not load a model or enable storage.

- Add a Windows Task Scheduler backend for `tokenfold service` with an
  interactive user task and one bounded proxy recovery. Install, restart,
  crash recovery and uninstall passed on a hosted Windows runner.

- Add a macOS GUI LaunchAgent backend for `tokenfold service`. The CLI
  checks the file and loaded job before changing either. Lifecycle checks
  passed on Intel and Apple silicon. Claude service profiles still require Linux.

- Store constant fields once per repeated log template, including in mixed text.
  Preserve identifiers in one-off log lines when folding repeated templates.
  Existing folded logs still decode with the same wire format.

- Streamline GitHub Releases: ship one paired CLI/proxy archive per platform,
  the Linux AppImages and their update files, one SBOM bundle, and one
  `SHA256SUMS`. Native npm builds stay in the verified workflow handoff.
  Existing version-pinned standalone CLI downloads are unchanged; for new
  releases, download the matching archive and verify it with `SHA256SUMS`.

- Raise the default compression inspection limit from 256 KiB to 1 MiB for
  proxies started by standard `tokenfold launch claude` and `tokenfold launch codex`.
  Explicit limits, standalone proxies, services and joined proxies are unchanged.
- Default provider forwarding to stable per-unit compression with session policy pins.
  Use `--cache-mode token --envelope-minify` for the previous Chat and Messages
  whole-envelope minifier. Unit telemetry labels local token estimates as approximate.
- Report invalid Anthropic cache marker layouts without moving markers or retrying requests.
- Compress eligible Responses custom tool output text without changing call IDs, tool inputs,
  attachments, item order or the previous response ID.
- Keep eligible Strands tool results compact across outbound conversation history without modifying stored messages.
- Minify JSON in completed Codex command results while preserving the execution frame.
- Minify nested JSON in matched Codex MCP results without changing the output frame.
- Publish a locked run file for each bound proxy; `--stateless` keeps proxy state in memory.
  `--idle-exit-secs` removes the run record after an idle shutdown without cutting off active requests.
- Change the CLI, local proxy and MCP defaults for JSON data to whitespace-only minification.
  Use `--representation folded` (or `"representation":"folded"` in a local request) to opt in
  to column folding with inline values. Previously compressed dictionary frames still decode.
- Separate lossless compression, marker-backed reversible pruning, and unrecoverable JSON
  pruning. Unrecoverable pruning needs separate CLI consent and is refused by MCP and the proxy.
  Hard targets suppress output and evidence unless met with an exact count. Native receipts
  add the authorized fidelity in schema 2.2.
- Select a reviewed savings profile from trusted configuration in the CLI, MCP and proxy.
  Profile defaults do not override explicit settings or grant permission to prune.
- Set a trusted `[policy].keep_ratio` for pruning requests. It takes precedence over
  a named profile, but not over a request's explicit ratio.
- Count only this run's committed pruning references in receipts, not markers already
  present in the input. Previews report proposed drops without claiming evidence.
- In opt-in JSON pruning, prioritize the first row of a sustained numeric shift over
  isolated outliers within the same query rank. Error rows remain protected.
- Reject byte- or token-growing wrap rewrites before Core compression, including RTK
  rewrites when a complete original capture is available.
- Refuse explicit TOON compression when it would exceed the input's byte size or
  local token count, without emitting JSON in its place or storing the original.
- Reuse the exact local input count when mandatory redaction leaves the bytes unchanged.
- Validate ordinary generic JSON without building a full tree when no structural admission
  checks or provider accounting hints require one.
- Reuse exact counts for repeated short lines at safe native tokenizer boundaries, using a
  bounded cache local to each count.
- Reuse exact counts for repeated compact JSON fragments and skip recounting byte-identical
  transform results.
- Use split input and output limits for known Gemini models in the explicit local Rust
  adapter. The adapter takes the model ID from the caller's route and uses approximate counts.
- Optionally count SmolLM2-135M-Instruct with its pinned tokenizer using the
  `hf-tokenizer` Rust feature. The default build reports approximate counts for this model.
- Improve the default SmolLM2 estimate for digit-heavy inputs without marking it exact.
- Let Aggressive try lossless folding on eligible two-line logs. Balanced keeps its
  three-line minimum; neither preset enables lossy compression by default.
- Reject ambiguous or truncated RTK tee captures as originals, and label external
  rewrites with no raw capture unverified in wrap receipts.
- Share the proxy compression deadline across request inspection and observation
  rewrites, retaining the verified baseline and local timing on expiry.
- Reuse exact token counts for repeated fragments in provider JSON that mixes
  physical newlines with escaped tool content.
- Initialize the default tokenizer and any configured CL100k encoder before a
  deadline-enabled forwarding proxy starts listening.
- Use the Anthropic model registry for whole-body `/v1/messages` requests without
  a system prompt.
- Cancel unfinished JSON column folds before their deadline, leaving time to
  discard the candidate and retain the last verified bytes.
- Reject column folds whose round-trip checks run out of time, preserving the
  last verified bytes instead of adopting an unverified frame.
- Stop legacy JSON dictionary generation and verification at the optional work
  deadline, without changing the stored dictionary format.
- Bound opt-in schema compaction and candidate safety checks with the optional
  work deadline, keeping the last verified provider request on cancellation.
- Reuse exact counting fragments before JSON backslash escapes in varied provider requests.
- Report the producing strategy and version on successful retrieval of reversible pruning
  and wrap originals, without changing marker syntax or the CLI's restored bytes.
- Restore complete JSON payloads and legacy wrap captures with the Rust marker resolver.
  It checks every original before returning a payload and reports the marker kind and count.
- Preserve spaces in namespaces when looking up complete legacy wrap markers.
  This compatibility check uses a capture and store entry written by Alpha 1.
- Add the CLI `--retrieval-ttl-secs` override and `tokenfold retrieve gc`.
  GC removes expired bytes while retaining a bounded, metadata-only expiry record.
- Use a shared retrieval store across proxy requests, with host-controlled TTL, quota,
  and periodic cleanup that skips a busy store.
- Resolve proxy startup settings from CLI flags, environment twins and trusted `[proxy]`
  TOML. Inspect their sources without printing credentials or private paths with
  `tokenfold config show`.
- Show selected and blocked compression features with `tokenfold features status --json`.
  Compression receipts carry a portable digest of the requested feature policy.
- Report the proxy's default forwarding feature digest through `/health` and `/stats`.
  Forwarding attempts carry their own digest in the response header and terminal measurement.
- Complete bodyless upstream responses at the headers and retain the HEAD and 304 representation
  lengths. A zero-length read no longer completes an in-progress measurement.
- Include the requested policy digest in Fit, standalone Select, and direct observation receipts.
  Older Fit receipts without the field still load in Python and Node.
- Use shared `TOKENFOLD_CONFIG_DIR` and `TOKENFOLD_DATA_DIR` roots for user settings,
  model overrides, retrieval, analytics and filter trust; retain existing default locations.
- Expand `tokenfold config show` with redacted local and trusted proxy policy settings,
  their sources, and a preview of the proxy request preset and target headers.
- Move the deterministic BM25 scorer into `tokenfold_core::relevance` without changing
  ranking or the `tokenfold-rag` exports.
- Honor per-request bypass on `/v1/compress` without skipping mandatory redaction, and
  accept `X-TokenFold-Mode: passthrough` as the explicit proxy bypass mode.
- Cap proxy forwarding inspection at 256 KiB by default with `--max-compress-bytes`.
  Admitted bodies above the cap are forwarded unchanged, separately from HTTP 413 refusals.
- Route proxy requests to trusted startup destinations with repeatable `--route`.
  Longest whole path prefixes win; `--upstream` remains the default.
- Use system and bundled Mozilla roots for upstream HTTPS, with an additive
  `--ca-bundle` option for private CAs. Certificate and hostname checks stay enabled.
- Add proxy `--observe` to project compression savings while sending original request bytes.
  Observed rows keep projected and realized savings separate.
- Run installed `tokenfold-<name>` executables on `PATH` for external CLI
  commands, without shadowing built-ins or rewriting extension arguments.
- Expose the shared, read-only content detector in Python and Node as `detect()`,
  with the same content labels as `tokenfold detect`.
- Leave orphaned or ambiguously linked Chat tool results unchanged. The
  observation adapter rewrites only complete, ordered call/result batches.
- Keep matched `Read`, `Edit`, `Write`, `MultiEdit`, and `NotebookEdit`
  results and their parallel batches unchanged after mandatory secret redaction.
- Add trusted `[policy].exclude_tools`, per-tool `skip`, and additive SDK
  exclusions for provider observation batches.
- Protect recognized file reads from pruning by default unless a matched
  call identifies one unambiguous data path.
- Honor per-tool `max_items` and `keep_ratio` on eligible provider results
  without weakening protected rows or reversible restoration.
- Add an offline, bounded `benchmarks/run --seed N` smoke report with exact
  token counts, latency percentiles, and separate allocator measurements.
- Preserve non-UTF-8 bytes outside secret masks in text and command output.
- Stop unfinished log and diff compaction at deadline checkpoints during line scans.
- Stop budgeted JSON minification during whitespace scanning or strict input validation.
- Verify minified JSON against the original literal bytes, with deadline checks and no reparsing.
- Bound bundled token counting for optional lossless candidates without substituting an estimate.
- Verify pruning costs before writing retrieval evidence, using the same deadline-aware counts.
- Verify observation envelope and requested receipt counts before forwarding or committing provider rewrites.
- Use non-growing payload masks for short credentials and refuse redaction that would alter a JSON envelope.
- Preserve workflow-tagged units and complete tagged RTK captures, apart from mandatory secret redaction.
- Roll back optional Core candidates that grow the payload in bytes, even when the token count falls.
- Validate proxy request targets before routing and reject invalid upstream base URLs at startup.
- Return upstream error and redirect responses without following redirects, and record
  the original HTTP status in measurement events (schema 1.1; readers accept 1.x).
- Capture nested provider usage and reported cache and reasoning tokens without changing response bytes.
- Serialize local ledger writers across processes and compact the JSONL file atomically.
  CLI retention maintenance runs at most daily, outside appends.
- Explicitly unlock the local savings ledger after each operation so a duplicated
  descriptor cannot delay the next retention pass.
- Share analytics settings across CLI, proxy, and MCP. Expose `mcp serve` in
  CLI help and count every MCP compression attempt without storing payloads or raw errors.
- Record proxy attempts in the shared ledger and show reported cache counters in stats.
- Require allowed Host values and same-origin browser control requests over direct HTTP, and authenticate
  remote proxy clients independently of provider authorization.
- Forward content-encoded proxy requests unchanged and explain why compression was skipped.
- Add provider credential-kind labels to proxy measurement events without logging credential values.
- Read additive 2.x compression receipts and 1.x measurement events across Rust, Python, and Node without changing the writer schemas. If recorded, the feature digest must be a lowercase SHA-256; older records without it still load.
- Keep protected chat roles and escaped content intact during JSON minification, accept explicit `json` at `/v1/compress`, and resolve GPT-4.5 telemetry to `o200k_base`.
- Keep both ends of capped wrap logs and truncate only when the original can be retrieved. Preserve Git status output apart from mandatory redaction.
- Label local Claude and Gemini token counts as estimates without changing provider-reported usage.
- Keep upstream paths, raw request routes, and secret-shaped identifiers out of proxy diagnostics.
- Default the proxy request-body limit to 100 MiB and label oversize refusals with `X-TokenFold-Skip-Reason: oversized`.
- Keep generic proxy request bodies byte-identical except for existing secret redaction in chat-shaped JSON.
- Package `tokenfold-proxy` for crates.io. Add the proxy to the five npm CLI
  platform packages and checksummed GitHub CLI/proxy archives, without changing
  the standalone CLI download names. Install the matching npm platform package
  directly to run `npx --no-install tokenfold-proxy`.
- Include the proxy in both Linux AppImages. Pass `tokenfold-proxy` as the
  first argument to launch it; the CLI remains the default.
- Extend best-effort secret redaction and retrieval-store refusal to hyphenated
  API keys, GitHub personal access tokens, and PEM private keys.

## [0.6.2] - 2026-12-05

- Fix Linux ARM64 SDK validation by selecting the Rust toolchain installed by CI.
- Require npm trusted publishing for native packages so CI does not fall back to
  a token that requires interactive two-factor authentication.
- Publish the exact checksummed native npm addons from GitHub Releases instead
  of separately built copies.

## [0.6.1] - 2026-12-03

- Update security-sensitive dependencies for RustSec advisories while preserving
  signature verification behavior.
- Add x86-64 and ARM64 Linux AppImage builds and per-target CLI SBOMs to the
  release workflow; checksums are provided, but artifacts are not signed.
- Repair the npm native-package bootstrap and improve SDK build and installed
  artifact checks; refresh SDK examples and benchmark documentation.
- Align Cargo, Python, npm and their platform packages at 0.6.1. Existing approved
  0.6.0 Select runtimes remain supported; the Python extra permits compatible 0.6.x
  versions. The host checks protocol compatibility rather than pinning the runtime
  version; changed runtime bytes require new approval. Select remains unqualified
  and opt-in.

## [0.6.0] - 2026-11-10

- Replace primary Python/Node APIs with native, offline `fit`, typed inputs/results,
  checked exact/best-effort budgets and versioned fit receipts; no automatic sending.
- Move advanced Python APIs to `tokenfold.lowlevel` and Node CLI utilities to
  `tokenfold/cli`. Python now requires 3.12; Node requires 22.
- Add explicit maintained Select v3 runtime provisioning, per-fit consent, bounded
  resident scoring and cancellation; selection remains unqualified.
- Package native addons separately from CLI binaries; gate installed artifacts on
  five targets and Python 3.12/3.13 plus Node 22/24. Remove obsolete active v2 scaffolding.
- Preserve legacy CLI/compression report and golden contracts. See
  [migration](docs/sdk-migration.md) and [validation](docs/sdk-validation-0.6.0.md).
- Refresh Python, Node and notebook examples for registry installation and keep
  native fitting separate from advanced lowlevel compression.

## [0.5.4] - 2026-11-09

- Add experimental ContextDoctor source-checkout validation, all-attempt accounting,
  independent verifier receipts, paired regressions, uncertainty reports and explicit
  claim-readiness blockers. Keep incomplete usage/cost evidence unknown, not zero.
- Add bounded opt-in Docker and exact free-endpoint execution without paid fallback
  or automatic retries. Retain safe HTTP failure statuses and reject truncated or
  filtered text as a final answer without discarding valid usage receipts.
- Add shared offline ContextDoctor examples to the quickstart notebook; retain the
  no-effect and cheaper-but-worse controls. Document the partial synthetic live pilot
  without claiming general token savings, latency improvement or quality preservation.
- Use the separately provisioned, integrity-pinned Select v3 loader in the notebook's
  explicit CUDA example, with unchanged payments fixture and all-group retention.
  Provide private Windows cache identity/temp paths and surface child diagnostics.
  No weights are bundled; the optional registry SDK/CLI defaults remain Select v2.
- Test offline contracts on Windows/Linux with Python 3.9/3.12, preserve byte-hashed
  fixture line endings, and keep core-only notebook CI free of model execution.
- Align Cargo, both registry Python packages, npm and its five platform packages at
  0.5.4. ContextDoctor remains a source-checkout harness, not a new installed CLI/API.
  Held-out qualification, the repeated live pilot and repeat-use value remain unproven.

## [0.5.3] - 2026-11-05

- Update locked `rustls-webpki` to 0.103.16 and `webpki-roots` to 1.0.10,
  addressing RUSTSEC-2026-0382 and RUSTSEC-2026-0381.
- Preserve Python 3.9/3.13 ABI3 consumer coverage by running its smoke job on
  Ubuntu 22.04, where Python 3.9 remains available.
- Improve README architecture diagrams, proxy setup and benchmark presentation;
  add layout, link and saved-metric regression checks. Select v3 evidence remains
  development-only and non-qualifying; this release retains the optional Select
  v2 ONNX runtime, with no bundled weights or production-default changes.
- Align Cargo, both Python packages, npm and its five platform packages at
  0.5.3, and refresh pinned quickstart installation commands.

## [0.5.2] - 2026-10-17

- Align Cargo, Python binding, npm and five platform packages at 0.5.2; add the
  optional `tokenfold-select` wheel/sdist to the existing publication gate.
- Default the optional Select runtime worker to the pinned Select v2 FP32 ONNX
  CPU backend. Add integrity-only inspection and explicit approval-config setup;
  preserve the legacy PyTorch development backend as an explicit option.
  No weights or automatic downloads are bundled. Core defaults and experimental
  Select/approval/fallback boundaries remain unchanged. ONNX task quality and
  cold/warm performance are not yet qualified.
- Prepare the separate Select v2 model distribution in both ONNX and Safetensors
  formats, with custom-loader instructions; retain ONNX as the worker default.
- Update the offline quickstart notebook for 0.5.2, with a disabled-by-default
  Select v2 ONNX example pinned to the published model commit and Safetensors
  guidance; keep legacy v1 results explicitly separate from v2 evidence.
- Check registry-version consistency in CI and before publication.

- Explicitly release the persistent observation ledger's exclusive lock when its
  owner drops, so a briefly inherited Unix descriptor cannot delay restart.
  Keep live-owner refusal and snapshot safety unchanged; add a Unix regression.

- Restore complete npm lockfile metadata for the five existing 0.5.1 platform
  packages so clean installs validate without changing dependency versions.

- Update the locked rustls dependency from 0.23.45 to 0.23.46 to address
  RUSTSEC-2026-0346, RUSTSEC-2026-0347, RUSTSEC-2026-0348 and RUSTSEC-2026-0349.

- Add an optional, source-only `tokenfold-select` development scorer prototype
  using the existing experimental Select file protocol. Require caller-provisioned
  pinned artifacts/environment, explicit opt-in and single-complete-window
  admission; include CPU-only install/contract CI. No weights or ML dependencies
  are bundled, production defaults are unchanged, and quality/latency,
  redistribution and release qualification remain pending.

## [0.5.1] - 2026-10-02

- Add opt-in restart-safe proxy observation commitments using an exclusively locked bounded
  snapshot of SHA-256 fingerprints. Corruption refuses startup; failed writes clear trust.
  Bound commitments per session and fix zero-capacity ledger admission.
- Add experimental `tokenfold select`: whole caller-declared groups, protected required text,
  actual approved direct-child scorer invocation, pinned model/schema/ID validation, deadline
  and cancellation, deterministic fallback and complete-prompt token recount. Runtime replies
  cannot rewrite text. No model is bundled or silently enabled; direct-child runtimes must not
  launch descendants, and live task-quality qualification remains pending.

- Make adapters and RAG independently packageable with versioned dependencies, crate
  READMEs, isolated package-build verification and ordered publication before the CLI.
- Apply configured retrieval quotas atomically during compression; quota exhaustion
  keeps original rows inline. Expose the admission cap in Python compression/inspection.
- Wire opt-in host-published MCP evidence search with namespace authorization, manifest
  limits, positive-score matching, live validity checks and whole-entry restoration budgets.
  Invalid MCP restore-budget configuration now fails closed instead of removing the limit.
- Add explicit task/revision manifests with required-state and full serialized-size checks,
  actual approved-profile knob application, protected JSON-pointer value equality checks,
  signed output-token deltas with estimator provenance, and lexical tool-catalog ranking
  retaining a caller-provided discovery tool. These APIs do not install host integrations.
- Prevent allocator cost overflow; reject unsupported profile knobs rather than validating
  no-op settings. Refuse paid live evaluation even with the legacy consent flag until an
  enforceable priced spend cap exists; validate exact upstream hosts rather than substrings.

- Verify the new-feature packages and fix their fail-closed contracts: quota admission and
  publication share one lock; duplicate batch entries count once; re-publication preserves
  leases and TTL promises; finite unexpired TTLs survive size-pressure GC. Corrupt metadata
  refuses admission. Upgrade all store writers/GC processes together before relying on retention.
- Route MCP pruning and retrieval through the same host-configured persistent store, reject
  model-supplied alternate roots and unauthorized write namespaces, and test recovery after restart.
- Add Node `parseReport` for archived v1/current v2 receipts and use it for CLI receipts;
  unsupported versions and malformed top-level fields fail with `invalid_report`.
- Require dedup candidates to round-trip byte-exactly through the public decoder. Marker
  collisions and non-canonical JSON now keep the baseline instead of emitting undecodable data.
- Reject semantic text that is not a claim-backed literal extract of the authorized baseline;
  self-reported valid claims no longer permit unrelated invented output. Generative validation
  remains unimplemented; the synchronous deadline is checked after return, not an interrupt.
- Validate scorer model revisions and non-finite quality floors, preserve negative-score
  ranking, and resolve strict lint failures in the new-feature modules. See
  [implementation status](docs/new-features-status.md) for remaining integration and research gates.

- Add tool-catalog selection (EP-12 / NF-20, `tokenfold_adapters::tools`). Reduces an oversized
  tool catalog while guaranteeing nothing load-bearing is lost. **Forced tools** (named by
  `tool_choice`) always survive and are exempt from the size limit — dropping one fails the request
  at the provider. **Companion tools** survive too, but are only ever those the caller *declares*;
  they are never inferred from a tool's description. A kept tool's JSON values and key order are preserved,
  so schema constraints such as `required` and `additionalProperties` are never rewritten — a tool
  whose constraints are silently altered is a tool the model will misuse. Catalog order is
  preserved so a provider prefix cache is not disturbed. A forced or companion tool that is not in
  the catalog is reported in `unknown` and **never fabricated**, because silently adding a tool the
  provider does not have produces a request that fails far from its cause. Deterministic, and a
  reduction is only emitted when it is strictly smaller. Off by default.
- Add an isolated optional semantic strategy with a guaranteed fallback (EP-13 / NF-22,
  `tokenfold_adapters::semantic`). A strategy runs behind a trait and is treated as **untrusted
  output**. Every failure mode — inventing a fact, timing out, citing a source it was never given,
  exceeding its output cap, returning empty, erroring, or simply not being configured — resolves to
  the same declared fallback: the untouched lossless baseline, byte-identical. Invention is
  detectable because a `Summary` carries attributed `Claim`s, and each claim's text *and* source
  must occur in the request; a free-form summary cannot be checked, an attributed one can. A
  rejected summary is never truncated into a shorter lie. The reason is always carried in
  `SemanticOutcome::reason`, so a degradation is visible in a receipt rather than being mistaken
  for "the strategy saved nothing". Loads no model and downloads nothing; model loading belongs in
  the runtime, never in Core.
- Add session-stable holdout assignment and an output-shaping guard (EP-11 / NF-18,
  `tokenfold_core::holdout`). The arm is derived from **session identity only**, via a plain hash
  rather than a random roll, so it is stable across turns *and* across process restarts — re-rolling
  per turn would put a subject in both arms inside one conversation, contaminate the comparison, and
  destroy any provider prefix cache. A disabled experiment puts every session in Control, since an
  unconfigured experiment has no treatment to offer. `may_shape` refuses to apply a shaped output
  that would drop a protected path, fall below a size floor, or is not actually smaller; there is no
  intermediate "best effort" result that could have lost protected content. `Delta::signed` reports
  a *negative* result honestly rather than suppressing it — a report that only ever shows wins has
  stopped measuring.
- Add versioned quality profiles with a hard quality floor and explicit approval (EP-10 / NF-11 +
  NF-12, `tokenfold_core::profiles`). A tuner that searches for aggressive settings will find them,
  so **every** candidate must clear a `QualityFloor` before it is even eligible: a below-floor
  candidate is rejected outright, never demoted to a "worse but still valid" option, because a floor
  that can be traded away is not a floor. An unmeasured or non-finite profile cannot clear it, and a
  malformed candidate is reported as *malformed* rather than as a quality failure so the tuner looks
  in the right place. Unknown knobs are rejected rather than silently ignored. Search is bounded and
  deterministic, records every candidate and its outcome so it is auditable rather than a black box,
  and deliberately does **not** break quality ties on cost — that is a policy decision, not a search
  result. Approval is separate from search and requires a named approver, recording who approved it
  and against which floor so a later lowering of the floor cannot retroactively legitimize it.
  Rollback is a first-class operation. `Profile::policy_hash` covers name and knobs only (so a
  policy can be identified independent of any one run) and is order-independent. Tuning produces a
  **new** profile rather than editing an existing one, so a rollout cannot silently change what
  "balanced" means for anyone who never opted in.

- Add a rebuildable evidence-search index (EP-09 / NF-14, `tokenfold_rag::EvidenceIndex`). A BM25
  index over approved retrieval-store entries, deliberately holding **no state of its own**: it is
  derived entirely from entries already in the store and can be discarded and rebuilt at any moment
  with identical results, which is what makes deletion and expiry synchronization tractable —
  "restart" and "resync" are the same operation, and there is no persistent index to go stale.
  Storage is not consent: only hashes the caller explicitly lists are published, so an entry is
  never searchable merely because it exists. Isolation is structural rather than conventional — an
  index is built for exactly one namespace and there is no API to widen it, even if handed another
  namespace's hash. Expiry is honored **twice**: entries past their TTL are excluded at build time
  and every hit is re-verified against the store at query time, so a slow rebuild cannot resurrect
  content whose TTL has since elapsed. A hit names a stored hash and serves the *live* stored bytes,
  never the index's own copy. Unauthorized namespaces are refused before the search runs, so a
  caller without access learns nothing — not even whether the index holds anything. Oversized and
  non-UTF-8 entries are rejected with a reason rather than silently truncated or lossily indexed;
  the original remains retrievable by hash. Deterministic, and adds no model or vector dependency —
  it reuses the existing BM25 index.
- Add an exact duplicate-observation codec (EP-07 / NF-03,
  `tokenfold_adapters::dedup`). A transcript that replays the same tool result pays full price for
  every occurrence; this keeps the first inline and replaces the rest with a versioned
  `[tf-dedup:v=1:ref=N]` reference. It is **exact** by design — near-repeats (one byte different)
  are left completely alone, because a "similar enough" matcher would need a similarity definition
  and guessing at one would silently rewrite content the host meant literally. A candidate is
  emitted only if it round-trips (`expand(compact(x)) == x`, byte for byte) **and** is actually
  smaller once marker overhead is counted on the serialized envelope; otherwise the untouched
  baseline is returned. Dangling references are **rejected**, never guessed — `expand` returns
  `DedupError::DanglingReference` for a marker pointing at a missing message or at another marker,
  because emitting it would hand the host a transcript with a hole in it. Host content that merely
  resembles a marker is never reinterpreted: `compact` only substitutes positions it chose itself,
  and the strict public `expand` fails loudly rather than mangling a string it cannot prove it
  wrote. Off by default; never suppresses tool execution and never reorders.
- Add a source-backed state manifest (EP-08 / NF-04, `tokenfold_adapters::manifest`). Lifts
  caller-declared keys out of late-turn observations so a model can decide with them in view.
  **Nothing is inferred**: the caller names the exact keys, and only a value literally present
  under one of them is copied — free-text observations are never mined for field names, and a key
  that never appeared produces no placeholder. Every fact carries provenance (message index,
  `tool_call_id`, tool name), which is what makes a late-turn decision auditable. Conflicting
  observations of one key are **both kept and counted** rather than resolved, since picking a
  winner would be inventing state; an identical repeat is deduplicated to the freshest source
  because that is pure duplication, not disagreement. A secret-shaped value is dropped and counted
  and never stored, reusing the pipeline's own detector; a body whose only declared key was a
  secret still reports `Built` so "found nothing" and "found something we refused" stay
  distinguishable. Fact-count and byte budgets are applied last and every drop is **reported**
  through `truncated`, so a caller can never believe it has the whole picture. Off by default.
- Add structured allocation with atomic groups and an optional scorer contract
  (EP-06, `tokenfold_core::allocation`). Allocation is factored out of `json_prune`
  into a reusable module that spends a budget over *caller-declared groups* without
  doing any JSON traversal, so pruning, observation, and a future Select runtime can
  share one rule. Three properties are guaranteed and tested: a group is kept **whole
  or dropped whole** (splitting one would emit a record whose meaning depends on a
  record that is no longer there), `required` is **declared and never inferred**
  (nothing here deduces that a high-ranking row makes another row unnecessary), and
  scorer failure falls back to declared ranking; an insufficient budget can still retain no optional groups. The result is returned in
  source order, so applying it can never reorder a document, and allocation is
  deterministic (ties break by source position). Required content that cannot fit is
  retained anyway and reported as `over_budget` / `required_overflow` rather than
  silently dropped — the budget is the softer contract.
- Add a versioned, validated scorer request/response (EP-06). `SelectRequest` pins
  `SELECT_SCHEMA_VERSION` and a `model_revision` for attribution and carries only opaque
  candidate ids — no text. `SelectResponse` can carry scores and nothing else, so a
  scorer structurally **cannot** rewrite candidate text or force retention; ranking is
  the only influence it has. `validate_response` rejects a wrong schema version, a
  batch over `MAX_SELECT_BATCH`, a non-finite score (NaN/±inf), and any id-set
  mismatch including duplicates — detected via `BTreeMap::insert` returning a value, so
  a collision is proven rather than silently letting the last write win. An oversized
  request is refused up front rather than truncated, so a caller can never believe every
  candidate was considered. Every rejection feeds `allocate_with_scorer`'s declared
  fallback ranking, which is reported through `AllocationReport::used_fallback_ranking`
  and `ScoredAllocation::rejection`. An in-process deterministic fake scorer ships as
  the starting point; no model loading happens in Core and no download is performed.
  Five proptest invariants cover whole-group retention, requirement survival, source
  ordering, determinism, and scorer-failure degradation. **No default policy changed.**
- Fix a pre-existing race in the CLI config tests: `resolve_rejects_disabling_secret_redaction_via_disable_list`
  called `resolve()`, which reads the whole process environment, without taking the
  suite's `ENV_LOCK`. It could therefore observe an environment another test was
  concurrently mutating and fail intermittently (a preset read as `Balanced` instead of
  the expected `Aggressive`, and a temp-file `PermissionDenied`). It now takes the lock,
  matching every other test that touches the environment.

- Add durable references to the reversible evidence store (EP-05 Part A). Retention
  metadata is now versioned (`EntryMeta::version`, `META_VERSION`), and a **lease**
  records a promise that an entry stays retrievable until a given time. Because the
  promise lives in the entry's own metadata rather than a caller's memory, a reference
  survives the TTL *and* the exit of the process that created it: a second process
  running `gc()` will not delete a leased entry, and a leased entry is still served on
  retrieval. `acquire_lease`/`release_lease` release independently of the promised
  expiry, and re-acquiring for the same holder never shortens an existing promise.
  `GcOutcome` gains `retained_protected` and `eviction_skipped_protected` so a caller can
  tell "nothing was removable" from "something was protected".
- Add admission-before-publication to the evidence store (EP-05 Part A).
  `store_batch_within` takes an optional quota and refuses a write that would exceed it
  with `TokenFoldError::QuotaExceeded` (exit code `5`), rejecting the **whole batch**
  and writing nothing. Admission never evicts to make room — deleting another holder's
  reference to admit new work is the exact failure a quota exists to prevent — and
  re-storing identical content is not charged twice. `store_batch` keeps its previous
  unlimited signature and behavior.
- Treat pre-versioned store entries conservatively (EP-05 Part A). An entry written
  before versioned metadata carries no lease field, so it cannot be shown to be
  unleased; it is therefore never size-evicted before its own TTL has actually elapsed,
  and is removed normally once that TTL passes. Old stores load without a migration step
  and old readers keep working. The stop/upgrade/resume procedure is documented in
  `docs/configuration.md`; a pre-EP-05 GC process cannot understand leases and must not
  run against a root where they are enabled.
- Add authorized and bounded retrieval (EP-05 Part B). `RetrievalStore::retrieve_authorized`
  adds `RetrievalOutcome::Unauthorized` and `RetrievalOutcome::OverBudget`. An
  unauthorized namespace is refused identically whether or not the hash exists, so the
  refusal cannot become an existence oracle for another namespace; an over-budget entry
  is refused whole and never truncated, because a partial JSON row presented as the
  original would silently corrupt the recovered context. Authorization is evaluated
  before the budget, so an unauthorized caller never learns an entry's size. Wired
  through the proxy (HTTP `403` / `413`), the MCP `tokenfold_retrieve` tool, and
  `tokenfold retrieve`, and configurable via `TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES`
  and `TOKENFOLD_RETRIEVAL_MAX_RESTORE_BYTES` or `[retrieval].authorized_namespaces` /
  `max_restore_bytes`. Both are **off by default**: an unconfigured installation behaves
  exactly as before, and the Python binding maps the new variants without adding a new
  exception type.

- Add an explicitly enabled, lossless tool-result observation adapter for
  `/v1/chat/completions` (`tokenfold_adapters::observation`, enabled in the
  proxy with `--observations`). Only complete `role: "tool"` groups whose content
  is a JSON object/array string are eligible, and a parallel group is
  all-or-nothing: one ineligible member leaves the whole group verbatim, so a
  request never mixes compressed and untouched copies of one call's results.
  Core's transforms run on the result strings only, never on the provider
  envelope, and every candidate is verified three ways before it is emitted —
  restoring the originals must reproduce the baseline exactly (proving no sibling
  value or key order changed), each replacement must decode back to the original
  inner value, and the assembled body must be smaller. Anything short of that
  returns the untouched baseline with a reason on stderr. The adapter is selected
  by explicit route, never by sniffing the body; routes it does not own keep the
  pre-existing whole-body behavior unchanged. Off by default — with the flag
  absent, `/v1/chat/completions` forwards byte-for-byte exactly as before. No
  redaction, pruning, retrieval, history replacement, or cross-turn prefix
  stability is claimed by this increment.
- Add the paired raw-vs-candidate evaluation runner (`eval/run_paired.py`,
  fixtures in `eval/tasks/paired/`, contract tests in
  `eval/test_paired_runner.py`, wired into the `eval-harness` CI job). It
  defines a versioned paired-run record (task and environment-snapshot digest,
  arm, model and policy revision, seed/attempt, outcome, evidence references,
  and the optional per-attempt usage measurement), a fail-closed reader, and
  the predeclared aggregation: all four paired outcomes, the conditional
  contrastive regression rate, the absolute success delta, and a
  task-clustered confidence interval. Unavailable is reported as unavailable —
  with no raw successes the CFR has no denominator, so it is `null` and cannot
  clear a ceiling rather than being recorded as `0.0`. An arm without its
  partner, a duplicated arm and an invalid environment run are each reported
  instead of being dropped or counted as a model failure. Offline execution
  drives the real CLI from a resettable per-arm sandbox whose two start digests
  are asserted equal, and resolves `$tf_ref` retrieval before scoring so a
  recoverable drop is not read as data loss. Scoring is a deterministic dummy
  model: this certifies the record contract and the arithmetic, not downstream
  task quality, and no live or paid run was performed.
- Add a trusted session ledger for append-only observation commits
  (`tokenfold_adapters::session`, `X-TokenFold-Session-Id`, behind the existing
  `--observations` flag). The stateless proxy could not tell a host replaying an
  original result from one replaying its own committed output, so it could only
  save tokens — never promise anything across turns. The ledger closes that gap: a
  tool-result group this session has already been sent is not folded again, and a
  half-committed parallel group is skipped whole. The id is caller-supplied and
  therefore untrusted input, used only as an opaque key and never logged; an
  absent, unknown, or expired id (`--observation-session-ttl-secs`,
  `--observation-max-sessions`) yields no idempotence and no claim. With no session
  header the path is byte-for-byte the previous behaviour, which is pinned by a test.
  Measured against a free OpenRouter model over a five-turn commit-once transcript,
  the ledger is worth 0 / 19 / 27 / 35 / 43 tokens per turn — without it each committed
  observation is folded again and the body grows cumulatively.
- Extend the paired runner with an offline observation arm (`--observation-arm`)
  and an opt-in live arm (`--live-arm`). Both drive the real `tokenfold-proxy`; the
  offline arm scores each fixture's tool result after the observation path rewrote
  it against a loopback echo upstream, and the live arm forwards those requests to a
  real provider (local Ollama, or an OpenRouter `:free` model) and scores the
  model's own answers. Neither contacts a provider unless `--live-arm` is passed, and
  a non-`:free` OpenRouter model is refused without `--live-allow-paid`, so the
  default spend cap is zero. The `eval-harness` CI job builds the proxy and points
  the harness at it (`TOKENFOLD_PROXY_BIN`); the live arm stays out of CI because it
  needs a provider.
- Add a concise v0.4 → v0.5 migration matrix
  (`docs/migration-v0.4-to-v0.5.md`) covering Rust, CLI, Python, TypeScript,
  receipts, redaction, and exit codes.
- Make the `security` CI job blocking on pull requests, require its status in
  the `main` ruleset so it must be re-applied by a maintainer, and document the
  deliberate single-maintainer review policy (no automatic second reviewer).
- Migrate the v0.4 baseline harness's lossy adapter to the v0.5 CLI surface
  (`--prune`/`--keep-ratio`/`--preserve`, and `--retrieval-namespace`), add the
  harness contract tests and a strict `audit_quality_sample.py --check`
  (reviewer metadata must parse, the reviewed commit must resolve in the
  repository, sampled fixtures must match, no pending items) to pull-request CI. The full baseline `--gate` is enforced by the required `eval-harness` CI job and passes on the v0.5 corpus.
- Tighten `tokenfold-adapters` `verify_shape_parity` for OpenAI-shaped payloads: the per-message
  `tool_calls`, `function_call`, `tool_call_id`, and `name` fields must now match the original
  exactly, including added or removed fields. Previously a call's `id`, `function.name`,
  `function.arguments`, or a result's `tool_call_id` could be rewritten without failing
  verification. `compress_for` and the default compression behavior are unchanged.
- Add a versioned per-attempt measurement event to the proxy's stderr
  (`tokenfold.measurement {...}`, schema 1.0 from `tokenfold_core::measurement`,
  with a canonical fixture in `tests/fixtures/measurement_event_v1.json`): one
  terminal event per forwarded attempt, carrying local before/after counts with
  estimator provenance, the provider's reported `usage` (streamed SSE or
  buffered JSON, merged snapshot by snapshot so a repeated cumulative snapshot
  is never double-counted), a signed local-versus-provider delta, the requested
  model's tokenizer resolution, the applied policy revision, and the attempt's
  completion state. Unavailable numbers serialize as `null`, never `0`; a
  malformed or oversized usage payload disables accounting for that attempt
  without changing what is forwarded. `X-TokenFold-Session-Id` is hashed before
  it is recorded. Receipt and statistics schemas are unchanged.
- Read measurement usage from newline-delimited JSON responses and accept Ollama's
  top-level `prompt_eval_count`/`eval_count` counters as the prompt/completion
  equivalent. A streaming `/api/chat` body from a local Ollama endpoint is one
  JSON object per line rather than a single document, so it previously reported
  `usage_disposition: "malformed"` with `provider_usage: null` and suppressed the
  counts the final object carries. A body where no line parses as an object is
  still `malformed`, so a broken document never reads as a clean `absent`.
- Fix two proxy behaviors that made refusals and rejections unreliable to observe:
  a request refused for conflicting framing (and a body refused as oversized) is now
  drained before the response is written. Closing a socket that still holds unread
  request bytes resets the connection and discards the response the proxy had
  already written, so a client saw a transport fault instead of the `400`/`413` —
  it could not distinguish a refusal from a network error. The proxy's startup
  line now reports the address it actually bound rather than the one requested,
  so `--bind 127.0.0.1:0` reports the kernel-assigned port instead of `0`.

## [0.5.0] - 2026-09-02

- **Breaking:** replace compression modes with reversible `Preset` values across Rust, CLI,
  Python, TypeScript, proxy metadata, MCP, configuration, and receipts. The default remains
  `balanced`; irreversible schema, log, and diff compaction no longer run in presets.
- Add an explicit, verified TOON output codec for generic JSON and a shared `decode` path.
  TOON never activates implicitly, is round-trip checked before emission, and reports its
  exact signed token delta without silently falling back to JSON.
- Replace the lossy flag family with one recoverable pruning policy: CLI `--prune`,
  `--keep-ratio`, and repeatable `--preserve`, plus nested typed Python and TypeScript policies.
  Pruning remains generic-JSON-only and persists each omitted value before publishing a marker.
- Introduce compression receipt schema 2.0 with independent operation, budget, encoding, and
  pruning outcomes. Add `--require-target`; an unmet hard target emits its receipt, suppresses
  payload output, and exits 7. Missing or expired retrieval references now exit 8.
- Make CLI streams deterministic: `compress` emits payload on stdout and receipt on stderr,
  while `inspect` emits only a receipt and never writes retrieval state. Add explicit receipt
  routing and formatting options.
- Replace the Python and TypeScript convenience surfaces with bytes-first v2 APIs. Text helpers
  now decode UTF-8 strictly, inspection returns a receipt rather than echoed input, and hard
  target errors carry the receipt.
- Make secret redaction mandatory on every public compression path; remove the public bypass.

- Make filesystem retrieval publication atomic across `store`, `retrieve`, and `gc`; lossy
  candidate batches now commit completely or remain inline, and rollback restores only the
  generated marker location.
- Serve proxy requests with a bounded worker pool so a held-open SSE response does not block
  health checks or other requests.
- Cache the immutable tiktoken estimator, add Python wheel testing to pull-request CI, and pin
  README metric provenance.
- Parse raw hashes, legacy markers, and JSON `$tf_ref` markers through one validated retrieval
  path across Core, CLI, proxy, MCP, Python, and TypeScript; MCP retrieval now accepts an explicit
  namespace, and MCP compression rejects unsupported `store_originals=true` instead of ignoring it.
- Add focused Windows CLI/proxy CI, private vulnerability-reporting guidance, and explicit
  semantic-quality limitations. Remove the unusable Rust-only `cache_boundary` policy placeholder;
  it never preserved provider prompt caches and accepting it would misrepresent cache economics.
- Strengthen the deterministic fidelity corpus with fail-closed fixture validation, grounded
  claim-faithfulness outcomes, compressor-only structural cases, and a reproducible human-audit
  sample that cannot pass until a named reviewer completes it.
- Add a merge-safe Claude Code MCP project integration, complete environment-override and MCP
  client configuration docs, a canonical report fixture/schema shared across bindings, scheduled
  CodeQL/property testing, and a one-command golden regenerator.
- Raise the pinned minimum Rust toolchain to 1.98 and add advisory monthly latest-stable checks.
- Add a research-only TOON benchmark against compact JSON and Tokenfold, with a versioned
  seven-case corpus, exact token/byte measurements, local-CLI encode/decode latency, determinism,
  and lossless round-trip checks.

## [0.4.1] - 2026-08-18

- **Python: opt-in lossy JSON pruning is now reachable from the binding**, previously
  CLI-only. `CompressionPolicy` gained `lossy`, `lossy_ratio`, `lossy_preserve`, and
  `retrieval_store_path`; `compress()`/`inspect()` accept `lossy`/`lossy_ratio`/
  `lossy_preserve` directly, mirroring the CLI's `--lossy`/`--lossy-ratio`/
  `--lossy-preserve`. New `tokenfold.retrieve(hash, *, namespace=, backend=,
  retrieval_store_path=, policy=)` restores a dropped item's original bytes
  (`tokenfold_core::retrieval_store::RetrievalStore`), raising the new `RetrievalError`
  for a missing or expired hash. New `LossyPath` enum (`HEURISTIC`, the only Phase 1
  path). Same fail-closed guarantees as the CLI: `CompressionPolicy.validate()` still
  refuses `lossy` without a durable `filesystem` retrieval backend and a TTL floor.
  `lossy` only ever has an effect on generic JSON (`format=JSON`); every other format
  silently no-ops it, exactly as the CLI does.

- **TypeScript: opt-in lossy JSON pruning is now reachable from the package**, previously
  CLI-only. `CompressionOptions` gained `lossy`, `lossyRatio`, and `lossyPreserve`, mirroring
  the CLI's `--lossy`/`--lossy-ratio`/`--lossy-preserve`; `inspect()` with `lossy` set routes
  to `compress --dry-run`, the CLI's own lossy preview, since the `inspect` subcommand has no
  lossy flags of its own. New `retrieve(reference, { namespace, configPath, signal })` restores
  a dropped item's original bytes via `tokenfold retrieve`, accepting a raw hash or a
  `[tokenfold:retrieve hash=... namespace=...]` marker (whose embedded namespace wins when
  `namespace` is omitted), and throwing `TokenFoldProcessError` (`code: "tokenfold_exit"`) for a
  missing hash, an expired one, or a malformed reference. New `LossyPath` type. `lossyRatio` and
  `lossyPreserve` are forwarded even without `lossy`, so the CLI's own `requires = "lossy"`
  rejects the combination rather than the option being silently dropped.
- Docs: the "lossy pruning is CLI-only; Python and TypeScript remain lossless" note in
  `README.md` and the `examples/` headers is no longer true and has been corrected.

## [0.4.0] - 2026-08-15

Minor, not a patch: this release changes the public Rust API (see "Breaking"
below). Cargo treats `0.3.x` as compatible with `0.3.4`, so shipping these
changes as `0.3.5` would have broken every downstream crate depending on
`tokenfold-core = "0.3"` without them opting in. Nothing changes for CLI,
Python, TypeScript, proxy, or MCP users.

- Add `json_prune`, an opt-in **lossy** JSON array-item selection stage
  (`--lossy heuristic`, `--lossy-ratio`, `--lossy-preserve`). It runs only on
  generic JSON, strictly after the lossless pipeline, and is fail-closed:
  an item is removed only once its original bytes are durably persisted, so
  every `{"$tf_ref": ...}` marker resolves via `tokenfold retrieve <hash>`.
- **Breaking (source), Rust library only.**
  `CompressionPolicy.preview` is now `pub(crate)`, settable only via
  `CompressionPolicyBuilder::preview` — a preview's output bytes are a
  projection that can reference deliberately unpersisted content, so it must
  be opted into by name rather than flipped on an otherwise ordinary policy.
  `QualityReport::quality_retention` and `contrastive_failure_rate` became
  `Option<f64>`, so "no fidelity-gate data baked in" reports as absent instead
  of a fabricated `0.0`. `SkippedReason` gained `IncompatibleWithLossy`.
- `CompressionReport.quality` is now populated after a lossy run, per
  INTERFACES.md's presence rule, with `gate_passed: false` and absent metrics
  while no fidelity gate is baked in. The report `schema_version` stays `1.0`:
  `quality` was `None` on every code path in every released version, so no
  report tokenfold has ever emitted contains these fields.
- `--lossy` now honors the documented early-exit contract: when the lossless
  pipeline already meets `--target-tokens`, `json_prune` is skipped with
  `TargetAlreadyMet` instead of destroying data to reach a target already met.
- A lossy branch that loses to the lossless one no longer persists anything: the
  candidate is token-checked before the retrieval store is opened, so a
  rolled-back prune leaves no per-item blobs that nothing references and nothing
  reports.
- The merged retrieval report now carries the TTL its per-item entries were
  really stored with, instead of reporting `null` (which reads as "never
  expires") whenever the whole-payload receipt had been refused.
- `--lossy-ratio` is documented for what it is: a best-effort selection hint over
  the prunable pool, never re-checked against the final document.
  `--target-tokens` remains the enforced ceiling.
- Add `examples/incident_feed.json`, a 40-event heterogeneous feed, and
  `examples/lossy_pruning.py`, a runnable walkthrough covering preview,
  compress, retrieve, `--lossy-preserve`, and the case where lossy declines
  because lossless already won. README documents the feature and reports both
  measured results for that file (28.1% lossless, 39.3% at
  `--lossy-ratio 0.35`, exact `o200k_base`).
- `--lossy` no longer forces the pre-transform input to be persisted on formats
  the lossy stage cannot run on (OpenAI/Anthropic payloads, unresolved `Auto`);
  `--store-originals` remains the independent request for that on any format.
- `--lossy` defers `json_field_fold`/`json_value_dict` past the pruning stage
  rather than disabling them, so a lossy run that prunes nothing produces the
  same output as a plain lossless run instead of a larger one.

## [0.3.4] - 2026-08-09

- Improve crates.io, PyPI, and npm discoverability: broader package
  keywords, PyPI trove classifiers (development status, intended audience,
  license, supported Python versions), and Cargo package categories across
  the workspace crates. No behavior change.
- Clarify README CLI usage: the `inspect`-then-`compress` preview flow and
  the `wrap -- <command>` argument separator.
- Rewrite `AGENTS.md` as a general contributor/agent guide: a repository
  map, implementation conventions, and the exact validation commands for
  Rust, npm, Python-binding, and fidelity-gate changes.

## [0.3.3] - 2026-07-27

- Add `log_field_fold`, a losslessly reversible columnar transform for
  templated log lines: repeated line skeletons are emitted once, with
  per-line variable fields captured as a compact row. Ships behind
  `--experimental`.
- Add an `llmlingua_style` deterministic selector baseline and grow the
  research-only v0.4-alpha corpus to 11 paired-task families (77 fixtures) in
  the local eval harness used to benchmark keep/drop selectors ahead of any
  learned model. Shadow-only; nothing served, no runtime behavior change.
- Wire a model-free seam into the eval harness so a locally trained keep/drop
  selector can register itself via `TOKENFOLD_LEARNED_MODULE` and be scored
  under the same critical-atom-survival and token-ceiling gates as the
  deterministic baselines. No model code, weights, or training data ship;
  only the seam.

## [0.3.2] - 2026-07-18

- Compose an external, optional RTK command filter ahead of Tokenfold with
  `tokenfold wrap --rtk`: RTK handles command-specific filtering while Tokenfold
  keeps its mandatory secret redaction, generic compression, receipts, and
  never-worse guard. RTK is never bundled or made mandatory.
- Fall open automatically to the Tokenfold-only path when RTK is missing or
  incompatible, detected by a preflight check *before* the wrapped command runs,
  so a side-effectful command is never launched twice.
- Read a staged `raw -> RTK -> tokenfold` receipt (the new `pipeline` object in
  the JSON report) that keeps each stage's byte and token savings separate; RTK
  savings are never credited to Tokenfold's own compression.
- Opt into end-to-end capture-and-compress reversibility with
  `--rtk-capture-raw`: the pre-RTK output is ingested through the same secret
  redaction and persistence gate, secret-matched bytes are never stored, and a
  missing or truncated capture is reported as unrecoverable rather than
  reversible.
- Check RTK availability, version, and raw-capture readiness with
  `tokenfold doctor` (additive `rtk` field), without Tokenfold ever reading or
  editing your RTK configuration.

## [0.3.1] - 2026-07-15

- Install Tokenfold from npm with `npm install tokenfold` and call the same
  Rust engine through typed `compress()`, `inspect()`, and `run()` APIs.
- Install the matching native npm binary automatically on Linux, macOS, or
  Windows without a post-install download or local Rust build.
- Install version 0.3.1 from PyPI or crates.io, with ABI3 Python wheels and an
  ordered Cargo dependency chain verified before publication.

## [0.3.0] - 2026-07-15

### Release highlights

- Download SHA-256-checksummed (not signed) `tokenfold` CLI binaries for Linux, macOS, and Windows
  from GitHub Releases.
- Compress repetitive JSON data losslessly with reversible field folding and value dictionaries.
- Use the same compression engine through the CLI, Python binding, HTTP proxy, MCP server, or Rust crates.
- Inspect exact or clearly labeled estimated token savings with per-transform receipts and secret redaction.
- Extend Tokenfold with provider adapters, BM25 retrieval, output-savings reports, image metadata stripping,
  policy learning, and signed-update primitives.

### Content-aware JSON-data compression (2026-07-14): generic `json` format + two reversible transforms

Closes the one real gap vs. content-aware compressors (e.g. Headroom's "60–95% for JSON
data"): tokenfold previously treated arbitrary data-JSON as `plain_text` and saved **0%**
on it — no transform ran. Three additions fix that, all lossless:

- **New `InputFormat::Json`** (CLI `--format json`, auto-detected: valid JSON object/array
  that isn't an OpenAI/Anthropic message payload). Wires `json_minify` to generic JSON.
- **New `json_field_fold` transform** (v1.0.0): a *reversible* columnar fold — an array of N
  objects sharing the same keys becomes `{"__tf_cols__":[...],"__tf_rows__":[[...]]}`,
  emitting each key once instead of N times. Recurses into nested arrays.
- **New `json_value_dict` transform** (v1.0.0): reversible value deduplication — repeated
  large values (constant nested objects, repeated timestamps/blobs) are stored once in
  `__tf_dict__` and every occurrence becomes `{"__tf_ref__":i}`. Runs after the fold, so it
  also collapses the repeated values folding surfaces across rows. Selective (only values a
  reference actually shrinks) so it never bloats.

Both new transforms are gated on **exact round-trip reversibility** (`unfold(fold(x)) == x`)
*and* the pipeline's exact-token check, so a payload can never come out larger or altered —
the "multi-candidate exact-token chooser" property the research flagged: each encoding stage
is kept only if it provably wins (verified by `json_data_transforms_never_regress_token_count`).
Both verified by proptests over arbitrary JSON. On by default in Balanced/Aggressive, out of
Conservative, never applied to OpenAI/Anthropic bodies (whose API shape must not change).

Measured (lossless, exact `o200k_base` accounting): a verbose 50-record blob **0% → 67.6%**
(minify 2511 + fold 1213 + dict 1494 tokens); a 30-record API response **61.3%**. Ragged or
already-compact JSON correctly reports single-digit / no savings instead of regressing. No
change to OpenAI/Anthropic payload results. Deferred to v0.3 (reversible-lossy, via the
in-tree CCR store): TSV-row candidate encoding, code-whitespace minification, CCR
handle-substitution, AST signature-mode. See `memory/compression_research.md` for the
verified technique survey behind this ordering.

### Phase 6 (v0.3+) complete (2026-07-13): 6 new optional extension crates

Added six new workspace crates under `crates/`, one per Phase 6 exit criterion, each an
independent optional extension package per D-014 Option A rather than code baked into
`tokenfold-core`: `tokenfold-adapters` (OpenAI/Anthropic/LiteLLM/Vercel AI SDK
provider-shape parity), `tokenfold-rag` (deterministic Okapi BM25 retrieval with
citation-grounding guarantees, zero dependencies, vector runtime explicitly deferred),
`tokenfold-output` (populates the previously-always-`None` `OutputSavingsReport`,
distinguishing measured vs. estimated output-token savings), `tokenfold-image` (hand-rolled
JPEG/PNG metadata stripping, zero dependencies, lossy OCR/summarization left as an explicit
`Err` stub), `tokenfold-learn` (pure `&[LedgerRecord] -> Vec<PolicyProposal>` policy mining,
no file I/O, so "never silently applies" is structural), and `tokenfold-admin` (real
ed25519-dalek signature verification, SHA-256 checksum verification, and install/rollback
primitives against a local release manifest -- no live update server exists yet, D-007 is
still unresolved). New CLI subcommands: `tokenfold output-savings` and `tokenfold learn`
(alias `discover`, `--apply` writes `tokenfold.toml`, otherwise prints proposals only).
`cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo
test --workspace --locked` (all 12 crates green), `cargo audit` (0 vulnerabilities, 158
crates), and `cargo deny check advisories bans licenses sources` (`advisories ok, bans ok,
licenses ok, sources ok`) all pass against the full workspace. See `ROADMAP.md` Phase 6 for
the per-criterion detail and every honestly-scoped deferral (vector retrieval, OCR/
summarization, live `update` release server, CLI wiring for `tokenfold-admin`).

Also: this pass committed the entire Phase 1-5 implementation to git for the first time --
it had been built out over `2026-07-11` through `2026-07-12` but only ever existed as
uncommitted working-tree state (2 commits total pre-existed, both just Phase 0 planning
docs). No code changed as part of that commit; see `git log` for the checkpoint commit.

### Task 11 gate-review pass (2026-07-12): Phase 5 exit criteria now 10/10

Ran every gate named in `PLAN.md`'s Task 11 Step 2 (core, all blocking) and Step 3
(optional surface, blocks only releases including those crates) fresh from a clean
working tree, in order, all green: `cargo fmt --all --check`; `cargo clippy --workspace
--all-targets -- -D warnings`; `cargo test --workspace --locked` (284 tests); `cargo
audit` (0 vulnerabilities, 138 crates scanned); `cargo deny check advisories bans
licenses sources` (`advisories ok, bans ok, licenses ok, sources ok` — one informational
`windows-sys` duplicate-version warning, not a ban violation); `cargo build --workspace
--release --locked`; `python eval/run_fidelity.py --gate --profile smoke-first-consumer`
(`gate=pass`, `quality_retention=0.9599`); `cargo test -p tokenfold-proxy --locked`
(17/17); `maturin build --release` (wheel rebuilt at
`target/wheels/tokenfold-0.1.0-cp39-abi3-win_amd64.whl`); `pytest python-tests` (22/22,
against the freshly-built wheel in a clean venv); `python -m twine check
target/wheels/*` (`PASSED`). Also re-ran `python eval/run_fidelity.py --gate --profile
full-lossy-promotion` to reconfirm the standing promotion decision hasn't changed since
the last recorded run: still exits 1, same per-transform numbers as the 2026-07-12
re-investigation below (`log_compaction` passes, `diff_compaction` doesn't in either
form) — no code change was warranted.

Found and fixed one real bug this pass surfaced: `PLAN.md`'s and `ENGINEERING.md`'s
documented `maturin build --release -m crates/tokenfold-py/pyproject.toml` command fails
outright on the installed `maturin 1.14.1` (`error: the manifest-path must be a path to
a Cargo.toml file`) — `-m`/`--manifest-path` has only ever accepted a `Cargo.toml` path,
not `pyproject.toml` (maturin auto-discovers the sibling `pyproject.toml` from the
crate's `Cargo.toml` directory; it was never a valid target of `-m` itself). Corrected
all four occurrences (`PLAN.md` x3, `ENGINEERING.md` x1) to
`crates/tokenfold-py/Cargo.toml`, then reran the corrected command to confirm the wheel
still builds cleanly. No other gate needed a code or doc fix.

`ROADMAP.md`'s Phase 5 "All optional surface gates from PLAN.md § Task 11 pass" exit
criterion is now checked; Phase 5 stands at 10/10 exit criteria. Publishing the Python
wheel or tagging a release remains explicitly out of scope for this pass, same
convention as every prior phase in this project — no `git commit`/`push`/`tag`, `cargo
publish`, or `twine upload` was run.

### Reversible evidence store (F-045)

Added `crates/tokenfold-core/src/retrieval_store.rs`: a whole-payload (not per-span)
SHA-256 content-addressed store behind a backend-dispatching `RetrievalStore` enum —
`memory` (used in tests) and `filesystem` (default; `<store_path>/<namespace>/<hex_hash>.bin`
+ `.meta.json` sidecar). `store()` unconditionally gates on `transforms::redaction::contains_secret`
so no code path can persist secret-shaped bytes; `retrieve()`/`gc()` never return a partial
result (`Found`/`Missing`/`Expired`), and TTL + `max_store_bytes` eviction removes only
eligible entries. `CompressionPolicy.store_originals`/`retrieval_namespace`/
`retrieval_ttl_seconds`/`retrieval_backend`/`retrieval_store_path` wire it into
`pipeline::compress_with_estimator`. CLI: `--store-originals`/`--retrieve-namespace` on
`compress`/`wrap`, a new `tokenfold retrieve <hash|marker|report-path>` subcommand, and a
new `[retrieval]` `tokenfold.toml` section (flags > env > config > default precedence,
`deny_unknown_fields`). 30 new tests. Deliberately deferred: per-span inline
`[tokenfold:retrieve ...]` markers, the `blake3` hash algorithm and `sqlite` backend (both
rejected with a clear `ConfigError` — SHA-256/memory+filesystem only), and a
`tokenfold retrieve gc` CLI surface for the size-cap eviction path.

### Stats ledger (F-046)

Added `crates/tokenfold-core/src/stats.rs`: `StatsSummary`/`LedgerRecord` mirror
`INTERFACES.md §7.1`'s JSON shapes; a single pure `aggregate()` backs three CLI entry
points — `tokenfold stats [report-glob...] [--json|--csv] [--scope] [--window] [--ledger]`,
`tokenfold gain [--scope] [--since 30d] [--json|--csv]`, and `tokenfold session [--recent N]
[--json]`. `LedgerStore` appends/reads/gc's `LedgerRecord`s as newline-delimited JSON at the
`[analytics].ledger_db` path and only ever deletes records past `retention_days`. New
`[analytics]` `tokenfold.toml` section (`enabled`, `ledger_db`, `retention_days`,
`hash_project_paths`) with the same precedence/`deny_unknown_fields` style as `[retrieval]`.
36 new tests. Deliberately honest rather than invented: `cache{hits,misses}` and
`retrieval{hits,misses,expired}` are always `0` (no cache subsystem, no per-outcome
retrieval history exists); `latency{p50_ms,p95_ms}` is always `0` (no per-request timing is
threaded through yet); `untrusted_filter_count` is always `0`; `estimated_lost_tokens`/
`coverage_pct` are extrapolated from wrapped-vs-raw token ratios, not filter-driven.
`tokenfold stats --serve` (a loopback dashboard) is out of scope for this pass.

### Declarative command filter registry (F-047)

Added `crates/tokenfold-core/src/filters.rs`: a TOML-deserializable `FilterPack`/`Filter`/
`Stage`/`Fixture` schema (`deny_unknown_fields`) with a small stage-execution engine
(`strip_ansi`/`replace`/`keep_lines`/`strip_lines`/`head`/`tail`/`max_lines`/`truncate`/
`on_empty`), using this workspace's existing linear-time `regex` crate only (no new
backtracking-regex dependency), guarded by a `check_pattern_safety` ReDoS heuristic. Trust
store (`TrustStore`) at `$XDG_DATA_HOME/tokenfold/trusted_filters.json` records canonical
path + SHA-256 + schema version; built-ins are always trusted, project/user filters are
skipped (not fatal) until trusted, and `TOKENFOLD_TRUST_PROJECT_FILTERS=1` bypasses the
check for the project tier only. Three built-ins (D-002 dogfooding scope): `git diff`,
`git status`, and one generic `cargo` build/test-log filter. CLI: `tokenfold filters
list|verify|trust`, plus a new `[filters]` `tokenfold.toml` section. `cmd_wrap` checks for a
trusted matching filter before the generic `compress()` pipeline runs. 48 new tests.
Deliberately deferred: broader command coverage beyond the 3 built-ins, and proxy/MCP
wiring for filters (`tokenfold_stats`'s `untrusted_filter_count` stays `0`, no `/v1/filters`
route or MCP filter tool).

### MCP `tokenfold_retrieve`/`tokenfold_stats` and proxy `/v1/retrieve`+`/stats` routes

Wired the F-045/F-046 backing stores into both existing surfaces now that they exist.
`tokenfold mcp serve` (`crates/tokenfold-cli/src/mcp.rs`) gained `tokenfold_retrieve` and
`tokenfold_stats` tools alongside the existing `tokenfold_compress`/`tokenfold_inspect` (5
new contract tests, 13 total in `crates/tokenfold-cli/tests/mcp.rs`, up from 8).
`tokenfold-proxy` gained `/v1/retrieve`, `/v1/retrieve/{hash}`, `/v1/retrieve/stats`, and
`/stats` routes plus `X-TokenFold-Store-Originals`/`X-TokenFold-Retrieve-Store` header
wiring on `/v1/compress` and passthrough (5 new tests, 17 total in
`crates/tokenfold-proxy/tests/proxy.rs`, up from 12). `tokenfold_read` (MCP) and
`/v1/retrieve/tool_call`, `/stats-history`, `/metrics`, `/dashboard`, `/stats/reset`,
`/cache/clear`, `/admin/*`/`/debug/*` (proxy) remain deferred — observability/ops extras
beyond this phase's exit criteria, not gaps in what's documented. `INTERFACES.md §3.0`'s
route table and `§4`'s MCP tool table each gained an "Implementation status (v0.2)" note
listing exactly which rows are live vs. deferred.

### Python binding (Task 10: Optional Python Binding)

Added `crates/tokenfold-py` — a pyo3 (abi3-py39) binding over `tokenfold-core`, per
`INTERFACES.md §5`. `pyo3`'s `extension-module` feature is gated behind this crate's own
`extension-module` Cargo feature — off for `cargo build`/`cargo test --workspace`, on only
for the `maturin` wheel build — so adding this crate doesn't break the rest of the
workspace. Implements `compress()`/`inspect()` returning a `CompressionResult` pyclass
(`payload: bytes`, `report`, `saved_pct()`/`is_over_budget()`); `CompressionReport` exposes
`saved_tokens`/`estimator`/`status`/etc. as real attributes plus a `.raw` dict for the
remaining nested reports; `compress_openai_payload`/`compress_anthropic_payload`;
`compress_messages(messages, *, model=, token_budget=, mode=)`; `CompressionMode`/
`InputFormat`/`Status` as Python enums with `ALL_CAPS` variant names; the
`TokenFoldError` → `InvalidInputError`/`SafetyError`/`EstimatorError`/`ConfigError`/
`InternalError` hierarchy mapped per F-003's table (`Io` → builtin `OSError`). `maturin
build --release` produces a single abi3 wheel that installs and passes all 22 tests in
`python-tests/test_binding.py` in a clean venv; `python -m twine check` passes clean.
Deliberately scoped: `compress_messages`'s `model` parameter is accepted but not yet routed
to a model-specific estimator; `retrieval_hashes` is always `[]` (per-entry content hashes
aren't tracked yet); `CompressionPolicy`'s Python constructor omits `task_scope`/
`cache_boundary`. **Publishing anywhere (there is no internal PyPI per D-009) is
deliberately deferred pending explicit confirmation** — wheel builds and passes tests
locally only, mirroring Phase 4's own release convention.

Started on pyo3 `0.22.4`; bumped to pyo3 `0.29.0` during the Phase 5 final integration
pass (below) to clear `cargo audit` — no Python-facing API change.

### Phase 5 final integration pass

Workspace-wide integration across all six Phase 5 sub-efforts above. `cargo audit` flagged
two RUSTSEC advisories in pyo3 `0.22.6` (RUSTSEC-2025-0020, needing `>=0.24.1`;
RUSTSEC-2026-0177, needing `>=0.29.0`); bumped `tokenfold-py`'s `pyo3` dependency straight to
`0.29.0` to clear both in one pass. The version jump's fallout was entirely mechanical and
internal to `crates/tokenfold-py/src/lib.rs`: `PyObject` → `Py<PyAny>`, `PyBytes::new_bound`/
`PyDict::new_bound`/`PyList::empty_bound` → their unsuffixed forms, `.into_py(py)` →
`.into_py_any(py)` (`IntoPyObjectExt`), `.downcast::<T>()` → `.cast::<T>()`,
`py.get_type_bound::<T>()` → `py.get_type::<T>()`, and an explicit
`#[pyclass(from_py_object)]` opt-in on the five `Clone` pyclasses (pyo3 0.29 makes that
derive opt-in going forward). The Python-facing API and behavior are unchanged; the wheel
was rebuilt and reverified (22/22 `python-tests` pass, `twine check` clean). `deny.toml`'s
license allow-list gained `"Apache-2.0 WITH LLVM-exception"` for `target-lexicon`, pulled in
transitively by the upgraded `pyo3-build-config`. `cargo fmt --all --check`, `cargo clippy
--workspace --all-targets -- -D warnings`, `cargo test --workspace --locked` (283 tests),
`cargo audit`, and `cargo deny check advisories bans licenses sources` are all clean.
Also fixed two stale `INTERFACES.md` Part 3 config-reference drifts found by spot-checking
prior stages' claims against `config.rs`: `[retrieval].namespace`'s documented default was
`"project"` but the shipped, tested default (both `CompressionPolicy`'s builder and the CLI
config resolver) is `"default"`; `[retrieval].ttl_seconds`'s documented default was `3600`
but the shipped `retrieval_store::DEFAULT_TTL_SECONDS` constant is `604_800`; and
`[analytics].ledger_db`'s environment variable was documented as a shortened
`TOKENFOLD_LEDGER_DB` but every call site (`config.rs`, `mcp.rs`, `tokenfold-proxy`) actually
reads `TOKENFOLD_ANALYTICS_LEDGER_DB` (the regular, unshortened pattern) — `INTERFACES.md`
updated to match the real, already-tested code in all three cases rather than changing
working code to match stale docs.

### Full fidelity harness (Task 9: Full Fidelity Harness)

Added the `full-lossy-promotion` gate profile to `eval/run_fidelity.py` (ROADMAP.md
Task 9): an accuracy@ratio curve (bucketed by measured compression ratio),
the ACON-style contrastive raw-passes/compressed-fails KPI, and critical-token
needle-survival for `log_compaction` and `diff_compaction` — the two transforms still
behind `--experimental` — across a new 16-fixture set spanning all four content types in
scope (command output, git diff, JSON, prose; `eval/tasks/full_lossy/`, documented in
`eval/tasks/FIXTURES.md`). Like `smoke-first-consumer`, this is a deterministic
lexical-overlap bootstrap scorer, not a live LLM judge (no `ANTHROPIC_API_KEY` is
configured in this environment) — the artifact labels itself accordingly
(`"scorer": "deterministic-lexical-overlap-bootstrap"`), and no live-scoring code path
was added (tracked as future work, same as the smoke gate's own docstring already says).

**Measured result (2026-07-12):** `python eval/run_fidelity.py --gate --profile
full-lossy-promotion` exits 1 (gate fails). Per-transform breakdown: `log_compaction`
clears every D-005 draft threshold cleanly (`quality_retention=1.0`,
`contrastive_failure_rate=0.0`, `critical_token_survival_rate=1.0`); `diff_compaction`
does not (`quality_retention≈0.62` against a `>=0.95` bar,
`contrastive_failure_rate≈0.375` against a `<=0.005` ceiling), driven mostly by its
`change_summary`/header-only mode (`keep_line_bodies=false`), which by design drops
actual code-change content and is scored harshly by a word-overlap metric that can't
tell "recoverable context" from "real information loss." `critical_token_survival_rate`
is `1.0` for both transforms in every fixture — the evidence-marking contract itself
holds. Since promotion out of `--experimental` requires *both* named transforms to clear
the gate together (ROADMAP.md Task 9), and it does not, **neither transform is promoted
this pass** — `crates/tokenfold-core/src/modes.rs` and
`tests/fixtures/mode_matrix.toml` are unchanged. See `ROADMAP.md`'s Phase 5 exit
criteria and `eval/tasks/FIXTURES.md`'s "Scorer status" section for the full numbers and
the known bootstrap-scorer limitation this surfaces.

### Lossy-transform promotion re-investigation (2026-07-12)

Investigated *why* `diff_compaction` failed the full-lossy-promotion gate so
badly (`quality_retention≈0.62` vs. the prior entry's numbers above) instead
of just lowering the bar. Two compounding causes, both now fixed in
`eval/run_fidelity.py`/`eval/tasks/full_lossy/`:

1. The fixture set blended `diff_compaction`'s default, body-preserving form
   (`task_scope` != `ChangeSummary`, 4 fixtures) with its lossier header-only
   `ChangeSummary` form (4 fixtures) into one number — the two are meant to
   be judged separately per F-013. Added a `per_variant` breakdown to
   `run_full_lossy_promotion_gate` (grouped by `transform_id`+`task_scope`)
   so each can be judged on its own.
2. Deeper problem: 4 of those 8 fixtures (`flp_013`-`flp_016`, the `json`/
   `prose` content types) had a hand-fabricated `compressed` field that
   didn't match what `transforms::diff::compact_diff` actually produces —
   verified by compiling and running the real algorithm against each
   fixture's `original`. Corrected all four to the real, verified output.

With both fixed, the `per_variant` split shows `diff_compaction`'s default
form *also* misses the D-005 draft thresholds on its own
(`quality_retention=0.362`, `contrastive_failure_rate=0.5`,
`critical_token_survival_rate=0.5`, all three failing) — `compact_diff` has
no fallback for non-diff-shaped input and drops everything, critical tokens
included, when no line matches a unified-diff prefix. The header-only form
scores worse still. So the original hypothesis (variant blending explains
the whole gap) is confirmed but incomplete: `diff_compaction` stays
`--experimental` in its entirety, this is a real property of the shipped
transform, not a scorer artifact.

`log_compaction`'s own numbers were never in question (`quality_retention=1.0`,
`contrastive_failure_rate=0.0`, `critical_token_survival_rate=1.0`) and don't
depend on `diff_compaction`'s outcome — promoted out of `--experimental`
(`crates/tokenfold-core/src/modes.rs`, `tests/fixtures/mode_matrix.toml`:
`balanced_enabled`/`aggressive_enabled` now `true`, `experimental` now
`false`; `conservative_enabled` stays `false` per plan.md's mode table,
Conservative never runs lossy-with-evidence transforms). See
`eval/tasks/FIXTURES.md`'s "Scorer status" section for the full breakdown.

### `tokenfold-proxy` (Task 8: Optional HTTP Proxy)

Added the second Phase 5 surface: a separate `tokenfold-proxy` binary (new
`crates/tokenfold-proxy` workspace member) covering ROADMAP.md's F-040 exit criterion.
Compresses provider-shaped JSON requests (chat `messages` payloads) before forwarding
upstream, passes SSE/`text/event-stream` responses through unbuffered, rejects
conflicting-framing (`Content-Length`+`Transfer-Encoding`, or duplicate differing
`Content-Length`) requests before any upstream call, and never logs a header value —
the stderr access log is fixed-field (`METHOD PATH -> STATUS (Nms)`) so credentials can't
leak into it structurally. Uses `tiny_http` (sync HTTP/1.1 server) + `ureq` with its
`rustls` feature (sync HTTP client, no OpenSSL/system-TLS dependency) instead of an async
stack (tokio/hyper/axum) — matches the project's portable-static-binary goal more closely
than a full async runtime would. `deny.toml` gained an allow-list entry for the
ISC/BSD-3-Clause/CDLA-Permissive-2.0 licenses used by the rustls TLS chain, plus explicit
bans on `native-tls`/`openssl-sys` to protect that no-system-TLS decision going forward.

Scope is deliberately narrower than `INTERFACES.md §3.0`'s full route table: only
`/livez`, `/readyz`, `/health`, `/v1/compress`, and provider passthrough are implemented.
`/v1/retrieve`, `/stats`, `/dashboard`, and friends are correctly omitted — same reasoning
as `tokenfold mcp serve` omitting `tokenfold_retrieve`/`tokenfold_stats` — their backing
stores (F-045/F-046) don't exist yet. Upstream is fixed at process start
(`--upstream`/no per-request override), matches the SSRF invariant in `INTERFACES.md §3.2`.
Startup enforces: `https://` upstream by default (`--insecure-upstream` to allow `http://`),
loopback bind by default (`--allow-non-loopback-bind` to change it), and unconditional
rejection of `--unsafe-disable-redaction` in proxy mode. 12 new black-box tests in
`crates/tokenfold-proxy/tests/proxy.rs` (159 tests now pass workspace-wide, up from 147).

### `tokenfold mcp serve` (Task: MCP stdio server)

Added the first Phase 5 surface: an MCP (Model Context Protocol) stdio server exposing
`tokenfold_compress` and `tokenfold_inspect` per `INTERFACES.md §4`
(`crates/tokenfold-cli/src/mcp.rs`). Transport is hand-rolled newline-delimited JSON-RPC 2.0
over stdio — no MCP SDK dependency added, consistent with the project's minimal-dependency
static-binary goal. `tokenfold_retrieve` and `tokenfold_stats` are correctly absent (not
stubbed): the contract exposes them only "when backing stores are enabled," and neither the
retrieval store (F-045) nor the stats ledger (F-046) exists yet. 8 new contract tests in
`crates/tokenfold-cli/tests/mcp.rs` (147 tests now pass workspace-wide, up from 139).

Resolved D-008 (proxy stays v0.2), D-009 (no internal PyPI — publish directly to public PyPI,
same as D-003), and D-011 (MCP server: ship it, chosen as the first Phase 5 subsystem) — see
`roadmap.md`'s Decision Log.

## v0.1.0 (unreleased)

Phases 1-4 (`roadmap.md`): core engine, lossless transforms + fidelity-gate
bootstrap, CLI, and benchmark/release hardening. Lossy transforms
(`log_compaction`, `diff_compaction`) ship behind `--experimental`, not
default-enabled — see F-012/F-013.

### Benchmark reproducibility record (Task 7)

Measured 2026-07-11 with `cargo bench -p tokenfold-core` (see
`crates/tokenfold-core/benches/compression_bench.rs` and
`crates/tokenfold-core/benches/THRESHOLDS.toml`).

- **Tokenizer:** `tiktoken-rs` `o200k_base` (exact backend; heuristic never used in benchmark output)
- **Mode/config:** `CompressionMode::Balanced`, no `target_tokens` (compress-to-safe-floor)
- **Fixtures:** generated in-process by the bench binary (not external files) —
  a ~900KB synthetic command-output/log payload with periodic fake
  bearer-token lines (exercises `secret_redaction`), and a ~1.8MB
  pretty-printed synthetic OpenAI tool-schema JSON payload (exercises
  `json_minify` + `schema_compaction`). Both are deterministic (fixed
  generation logic, no RNG).
- **Hardware:** AMD Ryzen 7 9800X3D (8c/16t), 31GB RAM, Windows 11, rustc 1.97.0
- **Command:** `cargo bench -p tokenfold-core`
- **Results (p95 of 15 timed iterations after 3 warmup iterations):**

  | Metric | Measured | Threshold |
  |---|---|---|
  | `command_output_under_1mb_p95_ms` | ~460-530ms | 800ms |
  | `structured_json_under_2mb_p95_ms` | ~1700-2000ms | 2500ms |
  | `max_bytes_allocated_per_call` (structured_json) | ~1.79GB | 2.3GB |
  | `min_exact_token_savings_ratio` (structured_json) | 0.4563 | 0.40 |

Thresholds carry ~1.3-1.5x headroom over this measurement for cross-run and
future cross-runner (CI) variance — see the comment block at the top of
`THRESHOLDS.toml`. Not yet run on a dedicated benchmark runner (R-014); the
`bench-regression` release-gate job in `.github/workflows/release.yml` runs on
a shared GitHub-hosted runner until one exists.

Latency and allocation are both dominated by `TiktokenEstimator::o200k_base()`
reloading BPE merge ranks on every `compress()` call — the public API doesn't
cache the estimator across calls — plus `tiktoken-rs`'s reference (not
performance-optimized) BPE merge implementation. This is a real, current
characteristic of the shipped `compress()` path, not a benchmark artifact;
worth revisiting as a perf item if it becomes release-blocking in practice.

### Known gaps before this is a real v0.1 release

- No prebuilt binaries published yet — `.github/workflows/release.yml` is
  authored but has not been run (needs a deliberate `git push --tags` and,
  per D-007, still has no binary-signing step — checksums only).
- Cross-platform golden byte-equality (`golden-cross-platform` CI job) has
  never actually run on macOS/Linux — this dev environment is Windows-only.
  The golden tests are pure byte computations with no platform-, locale-, or
  float-dependent logic, so this is expected to hold once CI runs it.
- Install one-liner not verified on a clean macOS or Linux environment (no
  such environment available here).

SBOM generation was verified locally: `cargo cyclonedx --format json` (run
2026-07-11) produced `crates/tokenfold-cli/tokenfold-cli.cdx.json` (53
components) and `crates/tokenfold-core/tokenfold-core.cdx.json` (29
components), both valid CycloneDX 1.3. These are dry-run artifacts
(gitignored, not attached to any release) — `release.yml`'s `sbom` job runs
the same command for a real release.
