# Report local savings

```sh
tokenfold gain --days 7
tokenfold gain --series daily --csv --days 30 > daily.csv
```

`--days 7` is shorthand for `--since 7d`, a rolling 168 hours, not seven
calendar dates. Choose one window option. The default is 30 days.

Daily CSV uses the configured local analytics ledger, not merged snapshots.
It replaces the normal two-section CSV with a single table:
`date,requests,raw_tokens,compressed_tokens,saved_tokens`. Only UTC dates with
records in the window appear, oldest first. The first and last dates can be
partial. Each day's savings are original minus compressed tokens, floored at
zero for that day, excluding projections. No request IDs or labels are included.

The proxy exposes the same daily totals as a JSON array on local TCP:
`GET /stats-history?since=7d` (default `30d`). Use the same ledger and window
when comparing with the CLI. A disabled ledger or an empty window returns
an empty array, not a series of zeroes. This endpoint does not contact an
upstream provider.

## Compare savings by attribution

```sh
tokenfold gain --today --by-client
tokenfold gain --by-provider --json
tokenfold gain --by-project
tokenfold gain --days 7 --by-model --json
tokenfold gain --days 30 --by-client --json
```

`--today` starts at midnight UTC and ends now. Unlike `--days 1`, it excludes
yesterday. The normal JSON summary expresses this window as elapsed seconds.
Choose one of `--today`, `--days` or `--since`.

Choose one grouping for a text report or JSON array, sorted by label. Each group
shows requests, original and compressed tokens, and net tokens saved (at least
zero), not projected savings. Groups omit individual requests. They are local
reports, not mergeable snapshots, and cannot be combined with scope labels,
CSV, HTML, Markdown, a series, merge or reset.

- **Provider:** `--by-provider` uses supported upstream or route labels, never
  an inferred host or model. Unlabelled requests appear as `unknown`.
- **Project, tag, agent or session:** `--by-project`, `--by-tag`, `--by-agent`
  and `--by-session` show opaque IDs. Missing or nonstandard IDs appear as
  `unknown`. See [proxy attribution](configuration.md#attribute-proxy-requests).
- **Model:** public model labels, coarse Claude/Gemini families or opaque model
  IDs. Missing or unrecognized labels appear as `unknown`.
- **Client:** launcher-owned proxies record `claude` or `codex` and the explicit
  Claude service records `claude`. These identify the proxy's launch mode, not
  the authenticated caller. Ordinary shared proxies and older unlabelled rows
  use the recording surface (`proxy`, `sdk`, `mcp`, `cli` or `wrap`). Client
  headers and upstream addresses do not determine the label.

## Roll up savings across local ledgers

On each participating installation, export its local ledger summary as UTF-8 JSON. Use the
same scope label and duration on every installation. Copy the snapshots to a trusted local
directory, then roll them up without contacting the installations or any provider:

```sh
# On installation A (and on B, using host-b.json):
tokenfold gain --json --scope project --since 30d > host-a.json

# On the rollup machine:
tokenfold gain --merge host-a.json host-b.json --scope project --since 30d --json
```

Use `--csv` instead of `--json` for CSV, or omit both for a short text summary. If an
installation uses a nondefault ledger, pass its configuration to the **export** command.
The merge command reads only the files you name. It does not read or update the local ledger
or resolve configuration. The rollup omits per-request rows, so it cannot be merged again;
re-run with the original snapshots instead.

- Supply 2–16 nonempty, unedited JSON snapshots from **distinct** ledgers, each with all its
  request rows (`recent_requests`). The combined limit is 64 MiB and 100,000 rows. Raw ledger
  JSONL and CSV are not snapshot inputs.
- The source durations must agree (`30d` and `720h` are equivalent). The report uses the
  rollup machine's clock and `--since` (default `30d`), which may be shorter but not longer
  than the source duration. Synchronize clocks before exporting: any row dated after the
  rollup time is rejected. Export at roughly the same time: snapshots don't record the
  export time or prove collection coverage, and the report cannot recover rows omitted by
  retention, earlier export times, or disabled analytics. `project` and `user` are labels,
  not attribution filters. Choose which ledgers belong in the rollup yourself.
- An overlapping request ID anywhere in the inputs fails the rollup, even outside the
  requested window. Reused proxy correlation IDs or an ID collision can also cause this
  refusal. Don't re-key requests to bypass it. Use only independent trusted snapshots; the
  command cannot identify the same underlying request recorded under different IDs or verify
  how a snapshot was produced.
- Keep source snapshots private. They contain ledger metadata such as times, request IDs,
  and project or model labels. They do not contain the original prompts or responses. Only
  the combined counts are printed; savings follow the ledger's token accounting and may
  include estimates, not verified billing savings.

## Clear the local ledger

To irreversibly clear the savings ledger, run `tokenfold gain --reset --yes`.
It uses your host configuration, `TOKENFOLD_CONFIG`, or an explicit trusted
`--config PATH`, and refuses to proceed if an automatically discovered project file would select a different ledger.
It does not contact providers or change configuration, exported reports, or the retrieval
store. An absent ledger is a no-op; an invalid or busy ledger is left intact.
A later operation with analytics enabled can still append new records. If you
need a stable empty ledger, stop its writers before clearing it.

Use `--json` for `{"reset":true,"removed_records":N}`. Reset cannot be combined
with reporting options or `--merge`. Export any report you intend to keep before
resetting, and store exported metadata privately.

### Reset through a running proxy

`POST /stats/reset` permanently clears **the entire configured analytics ledger**,
including rows from other clients sharing that file. The proxy must have analytics
enabled and a token configured via `--token-file` or `TOKENFOLD_PROXY_TOKEN`.
Use a direct TCP loopback connection and send the token in
`X-TokenFold-Proxy-Token`, even on localhost. The open-bind option does not
waive authentication. Do not expose this route through a reverse proxy.

Send exactly `{"confirm":true}` as JSON (maximum 128 bytes), with no query
parameters. Success returns `{"removed":N}` and invalidates this proxy's pending
usage turns. An absent ledger returns zero. HTTP 409 means the proxy could not
safely reset the ledger; check for active writers and verify the ledger before
retrying. In-flight requests and other processes may still add rows. This does
not clear metrics, quota state, receipts, retrieval data or exported reports.

## Static savings reports

Print a standalone HTML page or a Markdown table to standard output:

```sh
tokenfold gain --since 7d --html > savings.html
tokenfold gain --merge host-a.json host-b.json --markdown > savings.md
```

Both formats show aggregate counts and percentages, not billing or projected savings.
They omit scope labels, paths and request rows. Scope is a label, not a filter.
Use JSON instead for snapshots you intend to merge. Choose one report format;
neither static format can be combined with a ledger reset.
