# Fixture Registry — `eval/tasks/`

This file is the fixture-policy approval record for this corpus. Every
fixture in `tests/fixtures/**` and `eval/tasks/**` must have: data
classification, license/source note, PII scan result, retention owner,
approval record.

## Fixture set: `eval/tasks/smoke/`

10 hand-authored fixtures (`task_001.json` – `task_010.json`), covering four
transform IDs relevant to Phase 2 scope:

| `transform_id`      | Count | Fixtures                          |
|---------------------|-------|------------------------------------|
| `log_compaction`     | 3     | task_001, task_002, task_003       |
| `diff_compaction`     | 3     | task_004, task_005, task_006       |
| `json_minify`         | 2     | task_007, task_008                 |
| `schema_compaction`   | 2     | task_009, task_010                 |

Each fixture is a JSON object:

```json
{
  "id": "task_001",
  "transform_id": "log_compaction",
  "task_scope": "general",
  "original": "...",
  "compressed": "...",
  "critical_tokens": ["..."]
}
```

- `original` / `compressed` are short (a few lines each), hand-authored
  illustrations of that transform's documented behavior,
  not output captured from the real Rust transforms.
- `critical_tokens` are 1-3 short substrings (a unique error code, file
  path, request/order ID, or schema field name) that must survive verbatim
  in `compressed` for the compressed text to remain trustworthy.

### Fixture policy checklist (`smoke`)

- **Data classification:** `public`. All 10 fixtures are synthetic,
  hand-authored placeholder text (fake log lines, fake diffs, fake JSON
  payloads, fake tool schemas). None of it is real user, customer, or
  production data.
- **License/source:** Originally authored for this project as part of the
  Phase 2 fidelity-smoke-gate bootstrap (this commit). No external source,
  no third-party license implications.
- **PII/secret scan result:** None — synthetic placeholder text only. No
  real secrets, credentials, names, email addresses, or identifiers. IDs
  such as `req-77a1`, `ORD-88231`, `cus_1029`, `INV-7742`, and `user:9931`
  are fabricated for illustration only and do not correspond to any real
  request, order, customer, invoice, or user.
- **Retention owner:** Project maintainer.
- **Approval record:** Authored and self-approved as part of the Phase 2
  fidelity-smoke-gate bootstrap (`eval/run_fidelity.py`, this fixture set).
  No separate reviewer sign-off has occurred yet; treat this fixture set as
  a mechanism-proving bootstrap, not a reviewed, first-consumer-representative
  corpus.

## Fixture set: `eval/tasks/full_lossy/`

16 hand-authored fixtures (`flp_001.json` – `flp_016.json`) backing the
`full-lossy-promotion` gate profile: an accuracy@ratio
sweep, the contrastive KPI, and critical-token needle-survival for
`log_compaction` (explicit opt-in, excluded from presets) and
`diff_compaction` (experimental). The historical profile name is unchanged;
a pass is not permission to enable a transform by default. The fixture set
covers command output, git diff, JSON, and prose.

| `transform_id`    | Count | Content types (2 fixtures each: light/heavy ratio) | Fixtures        |
|-------------------|-------|----------------------------------------------------|-----------------|
| `log_compaction`  | 8     | command_output, json, prose, git_diff              | flp_001-flp_008 |
| `diff_compaction` | 8     | git_diff, command_output, json, prose              | flp_009-flp_016 |

Each fixture is a JSON object with the same shape as `eval/tasks/smoke/`'s,
plus one additional field:

```json
{
  "id": "flp_001",
  "transform_id": "log_compaction",
  "task_scope": "general",
  "content_type": "command_output",
  "original": "...",
  "compressed": "...",
  "critical_tokens": ["..."]
}
```

- `content_type` is one of `command_output` / `git_diff` / `json` / `prose`
  — descriptive metadata for the accuracy@ratio breakdown, not consumed by
  `pipeline_for`'s `InputFormat` routing.
- Unlike `eval/tasks/smoke/`'s fixtures (which just illustrate documented
  behavior loosely), every `light`/`heavy` pair here is built by hand-tracing
  the real Rust algorithm each transform ships with (`transforms::logs::compact`'s
  `[repeated Nx]` adjacent-run collapsing; `transforms::diff::compact_diff`'s
  structural/change/context line classification, with `light` = `code_review`
  (`keep_line_bodies = true`, context-only dropped) and `heavy` = `change_summary`
  (`keep_line_bodies = false`, header-only) — see `crates/tokenfold-core/src/pipeline.rs`'s
  `keep_line_bodies = policy.task_scope != TaskScope::ChangeSummary`). `compressed`
  never rewords a surviving line/field/sentence — it only ever drops whole
  ones and inserts a bracketed evidence marker, exactly like the real
  transforms do. The `ratio` sweep point (`light` vs. `heavy`) comes from how
  much is dropped (more consecutive repeats for `log_compaction`; context-only
  vs. header-only for `diff_compaction`), not from paraphrasing what survives.
  **Correction (2026-07-12):** `flp_013`-`flp_016` (`diff_compaction`'s `json`/
  `prose` content-type pairs) originally violated this rule — their
  `compressed` fields depicted a hypothetical smarter, field-aware compaction
  (e.g. `"note": "[2 metadata fields dropped]"`) that `compact_diff` does not
  implement. Verified by compiling and running the real algorithm against
  each fixture's `original`; the actual output for all four is a single
  evidence marker (`"[25 context lines dropped]"` / `"[25 lines dropped]"` /
  `"[6 context lines dropped]"` / `"[6 lines dropped]"`), because `classify_line`
  only recognizes literal unified-diff line prefixes (`diff --git`, `index `,
  `--- `, `+++ `, `@@`, `+`, `-`) — JSON and prose content never contains
  those, so every line is `Context` and the whole input is dropped, critical
  tokens included. Fixtures were corrected to this real output; see "Scorer
  status" below for what that reveals about `diff_compaction`'s promotion
  eligibility.
- `critical_tokens` for `diff_compaction`'s `heavy` (header-only) fixtures are
  deliberately scoped to identifiers that survive in `Structural` lines (file
  names, hunk headers) rather than ones embedded only in dropped change
  bodies — this matches the transform's actual design intent (header-only
  mode is only ever selected for `TaskScope::ChangeSummary`, where file/hunk
  identity is what must survive, not exact code content). This assumes the
  input actually contains diff-syntax `Structural` lines in the first place;
  for the `json`/`prose` content-type fixtures there are none, so the chosen
  critical tokens (file name, error code) do not survive either — a real,
  now-corrected measured gap, not a fixture-choice problem.

### Fixture policy checklist (`full_lossy`)

- **Data classification:** `public`. All 16 fixtures are synthetic,
  hand-authored placeholder text (fake package-manager/CI output, fake git
  diffs and Terraform-style resource diffs, fake JSON log lines and diff
  records, fake incident/PR narration). None of it is real user, customer,
  or production data.
- **License/source:** Originally authored for this project as part of the
  Phase 5 / Task 9 full-lossy-promotion fidelity gate (this commit). No
  external source, no third-party license implications.
- **PII/secret scan result:** None — synthetic placeholder text only. No
  real secrets, credentials, names, email addresses, or identifiers. IDs
  such as `ORD-5521`, `ORD-9004`, `REL-4471`, `INV_TIMEOUT`, `INV_STALE`,
  and `RL_429` are fabricated for illustration only and do not correspond to
  any real order, release, or incident.
- **Retention owner:** Project maintainer.
- **Approval record:** Authored and self-approved as part of the Phase 5 /
  Task 9 full-lossy-promotion gate (`eval/run_fidelity.py`, this fixture
  set). No separate reviewer sign-off has occurred yet — same caveat as the
  smoke fixture set above: this is a mechanism-and-signal-proving bootstrap
  corpus, not a reviewed, first-consumer-representative one.

## Scorer status: deterministic bootstrap, not a real quality judge

Both `eval/run_fidelity.py` profiles score every fixture with a
**deterministic lexical-overlap proxy** (whitespace-token set overlap
between `original` and `compressed`) instead of a real downstream-task
quality judgment, because no live model judge is wired up yet (no
`ANTHROPIC_API_KEY` is configured, and the real thresholds are still an open
decision, so the gate's current numbers are drafts). `smoke-first-consumer`
hardcodes `contrastive_failure_rate` to `0.0` for every fixture (no
contrastive check is attempted there at all); `full-lossy-promotion`
computes a less trivial, but still deterministic and still not
live-judged, contrastive proxy (see `run_fidelity.py`'s
`_contrastive_failure_proxy`). Upgrading to a real LLM-judged accuracy@ratio
harness — with a pinned model version and live credentials, producing
genuine `quality_retention` and `contrastive_failure_rate` numbers against
real downstream tasks — is tracked as future work, to be done once the
fidelity thresholds are finalized. Until then, a passing gate here proves
the harness mechanism (and, for `full-lossy-promotion`, a real if crude
lexical signal) works — it does not certify that any transform meets the
real fidelity bar a live judge would apply.

Note on `full-lossy-promotion`'s measured result (2026-07-12
re-investigation): the lexical-overlap proxy is known to
underscore transforms that deliberately drop unchanged context on the
theory that context is recoverable (a live judge could recognize that; this
proxy just counts missing words). That alone was the original hypothesis
for why `diff_compaction` failed the gate — its fixture set blends the
default, body-preserving form (`task_scope` != `change_summary`, 4
fixtures) with the lossier header-only `change_summary` form (4 fixtures)
into one blended `quality_retention`/`contrastive_failure_rate` number for
`diff_compaction`. `run_fidelity.py`'s `per_variant` breakdown (added this
pass) separates them, and the hypothesis is *confirmed but incomplete*:
splitting the two variants does not rescue the default form.

The full explanation has two parts:
1. **Confirmed:** the two `task_scope` variants were blended together, and
   the header-only form is (by design) much lossier than the default form.
2. **The real, deeper cause:** 4 of the 8 `diff_compaction` fixtures
   (`flp_013`-`flp_016`, the `json`/`prose` content types) had fabricated
   `compressed` fields that did not match the real transform's output (see
   the "Correction" note above). Once corrected to the verified real
   output, both `task_scope` variants score far *worse*, not better,
   because `compact_diff` 1.0 had no fallback for non-diff-shaped input: it
   drops literally everything (including critical tokens) when no line
   matches a recognized unified-diff prefix. This is a genuine property of
   the historical transform, not a scorer artifact.

Version 1.1 checks the entire patch before dropping any context. The Rust
regression test replays all eight original inputs: 009–010 have inconsistent
hunk counts, 011–012 omit the file header pair, and 013–016 are not patches.
All eight now pass through unchanged. The stored outputs and historical gate
are deliberately unchanged. Refusals do not measure compaction quality;
promotion still requires independent evidence on valid patches.

Use the profile's `per_variant` results to examine both forms separately.
Keep deterministic fixture results separate from held-out task fidelity.

## Fixture set: `eval/tasks/paired/`

5 hand-authored fixtures backing `eval/run_paired.py`'s paired raw-vs-candidate
aggregation and its offline driver. One per failure mode the contract names:

| `id`                                | `family`               | What it pins |
|-------------------------------------|------------------------|--------------|
| `paired_numeric_threshold_001`       | `numeric_threshold`    | A required numeric literal (`breach_threshold_ms`) that the answer is a comparison *against*; losing it yields a plausible wrong answer rather than an obvious failure. |
| `paired_negation_001`               | `negation`             | One service differs from four sharing a property, so dropping any of the four surfaces a different, equally plausible name. |
| `paired_earlier_id_001`             | `earlier_id_reference` | An identifier introduced at step 1 and referenced by three later steps; compressing the earliest step alone orphans every reference while the payload still looks complete. |
| `paired_dependent_calls_001`        | `dependent_tool_calls` | Each call's argument is a prior call's output, so a dropped producer silently invalidates a consumer that still parses. |
| `paired_pruned_row_001`             | `needed_pruned_row`    | A row recoverable pruning may drop that the task still needs. At ratio `0.1` it *is* dropped (9 markers), so retrieval resolution is what separates "recoverable" from "lost" — a non-discriminating version of this fixture would pass against a pruner that dropped nothing. |

Each is `{id, family, tier, source, query, gold_answer, critical_atoms, notes}`;
`load_tasks` fails closed on an ungrounded atom, a missing `gold_answer`, or a
duplicate id.

### Fixture policy checklist (`paired`)

- **Data classification:** `public`. All 5 fixtures are synthetic,
  hand-authored tool-result payloads (fake metrics, deploy status, trace
  steps, dependent tool calls, shipment records). No real user, customer, or
  production data.
- **License/source:** Authored for this project alongside `eval/run_paired.py`.
  No external source, no third-party license implications.
- **PII/secret scan result:** None. IDs (`rq-4c1f90ab`, `sh-1003`, `acct-88213`,
  `res_5510`, `rel-2026-09-30-3`) are fabricated and use `.invalid`/reserved-looking
  hostnames. No real secrets, credentials, names, or email addresses.
- **Retention owner:** Project maintainer.
- **Approval record:** Authored and self-approved with the paired runner. No
  separate reviewer sign-off; this is a mechanism-proving corpus, not a
  reviewed, first-consumer-representative one.

### Scorer status for `paired/`

`run_paired.py --run-offline` scores with a **deterministic dummy model**, not a
real one: it returns the gold answer if the observation still carries it
(whitespace-insensitively, resolved through `$tf_ref` retrieval first) and a
fixed `<unavailable>` otherwise. A green offline run therefore proves the record
contract, the pairing, the sandbox and the aggregation — it is **not** evidence
about any real model's reasoning, and it cannot promote a lossy default. Live
budgeted execution is a separate, unapproved step.

`structural_check` (well-formed envelope + declared-atom survival) is reported
separately from `downstream_success` on purpose: a payload can be perfectly
well-formed and already useless, and conflating the two is how a broken
transform gets reported as a quality regression — or the reverse.

scores `quality_retention=0.362`, `contrastive_failure_rate=0.5`,
`critical_token_survival_rate=0.5` — all three miss the draft
Balanced thresholds (`>=0.95` / `<=0.005` / `>=0.99`), and the header-only
`change_summary` form scores worse still (`quality_retention=0.211`,
`contrastive_failure_rate=0.75`, `critical_token_survival_rate=0.5`).
Per this task's "do not fudge the numbers" instruction, `diff_compaction`
stays `--experimental` in its entirety — neither form clears the bar on its
own — while `log_compaction` (whose behavior doesn't branch on
`task_scope` and clears every threshold at `1.0`/`0.0`/`1.0`) is promoted.
The resulting disposition is recorded in `tests/fixtures/mode_matrix.toml`
(and mirrored in `crates/tokenfold-core/src/modes.rs`): `log_compaction`
`experimental = false`, `diff_compaction` `experimental = true`.
