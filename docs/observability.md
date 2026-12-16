# Local proxy observability

The Tokenfold proxy serves process-local Prometheus metrics at
[`GET /metrics`](configuration.md#proxy-metrics). These optional recipes do not
change the proxy configuration, send OTLP, install a service, or upload
telemetry. Run collectors and dashboards on the same host as the loopback TCP
proxy (the examples use `127.0.0.1:8787`). Loopback inside a separate container
or VM is not the proxy's loopback.

To see the initial series without making any provider requests, start a
disposable proxy in a separate terminal:

```sh
tokenfold-proxy --bind 127.0.0.1:8787 --upstream http://127.0.0.1:1 --insecure-upstream --no-env-proxy --stateless
curl --noproxy '*' --fail http://127.0.0.1:8787/metrics
```

The upstream address is an unused local port; this example only scrapes
`/metrics`, which never contacts the upstream. Use your existing loopback
proxy instead to observe real traffic. Do not expose the proxy to collect metrics
from another host or put provider credentials in a scrape configuration.

## OpenTelemetry Collector: inspect metrics locally

Use a locally available Collector distribution that includes the
[Prometheus receiver](https://github.com/open-telemetry/opentelemetry-collector-contrib/blob/main/receiver/prometheusreceiver/README.md)
and `debug` exporter (for example, `otelcol-contrib`). From the checkout root:

```sh
otelcol-contrib validate --config=examples/otel/tokenfold-collector.yaml
otelcol-contrib --config=examples/otel/tokenfold-collector.yaml
```

The [Collector recipe](../examples/otel/tokenfold-collector.yaml) scrapes
every 15 seconds and writes metric details to local console logs only. After
a scrape, look for histogram family `tokenfold_proxy_request_duration_seconds`
in the output; stop the foreground Collector after inspection. The Collector
does not listen for OTLP, export to a backend, or serve its own internal
metrics in this example. See
[Collector configuration](https://opentelemetry.io/docs/collector/configuration/)
for the validation command and component syntax.

## Grafana: monitor with a local Prometheus data source

For Grafana, scrape the Tokenfold endpoint directly from your local Prometheus.
This preserves the original Prometheus series without a Collector round trip.
Add this job under `scrape_configs` in your
[Prometheus configuration](https://prometheus.io/docs/prometheus/latest/configuration/configuration/):

```yaml
scrape_configs:
  - job_name: tokenfold
    scrape_interval: 15s
    scrape_timeout: 5s
    metrics_path: /metrics
    follow_redirects: false
    proxy_from_environment: false
    static_configs:
      - targets: ["127.0.0.1:8787"]
```

In your local Grafana, [import the JSON dashboard](https://grafana.com/docs/grafana/latest/visualizations/dashboards/build-dashboards/import-dashboards/)
from [`examples/grafana/tokenfold.json`](../examples/grafana/tokenfold.json) and
select that Prometheus data source. Keep the `tokenfold` job name (or edit the
panel selectors) and match the data source scrape interval to Prometheus.

- **Throughput and queue rejections:** completed non-control worker requests
  and separately any full-queue rejections, which can include scrapes.
- **Worker p95 / local preparation p95:** estimated percentiles from fixed
  histogram buckets. Worker latency excludes queue wait; preparation includes
  observe mode and does not count upstream retries as new work.
- **Mean local input token savings:** mean of per-preparation fractions with
  exact counts and nonzero input, excluding observe mode. It is not a
  token-weighted fleet ratio, delivery measurement, or provider billing.

A fresh process exposes zeroed counters. Rates need multiple scrapes;
latency and savings panels can stay empty until eligible traffic occurs. A
scrape can return 503 when the queue is full. Metrics reset on proxy restart.

## Check the dashboard against the running proxy

The Linux CI test runs the dependency-free selector check with the
already-built debug proxy. Before artifact upload, the Linux release-binary
job also runs a checksum-pinned `promtool check metrics` on empty and populated
scrapes in a loopback-only network namespace. It does not start Prometheus.
To repeat the selector check locally, pass your built binary
(use `.exe` on Windows):

```sh
python3 scripts/test_observability_recipes.py target/debug/tokenfold-proxy
```

The check starts a stateless loopback proxy on an OS-assigned port and compares
dashboard metric selectors with a real scrape. If `promtool` is already
available, pass `--promtool /path/to/promtool` to lint the same scrape. The
check does not launch Grafana or a Collector, or evaluate PromQL.

## Local latency percentiles

With analytics enabled, the proxy records timings in its existing local ledger.
Point the CLI at that same ledger. No collector or provider connection is needed.

```sh
tokenfold perf --since 24h
tokenfold perf --json
```

The default window is 30 days. Each series reports its own sample count and
nearest-rank p50 and p95 in milliseconds:

- `transform_ms`: measured local request preparation, counted once across retries.
- `upstream_ttfb_ms`: dispatch to final upstream response **headers**, including
  retries and backoff. This approximates first byte, not first generated token.
  No sample is recorded when the proxy gets no upstream response.
- `total_ms`: handler start after admission and upload through handing the response
  to the transport, including streaming. Excludes ledger writes and does not
  measure delivery to the client.

These are recorded forwards, not success-only samples. Old or unmeasured rows
are excluded per series, not counted as zero. With no samples, human output says
`unavailable`; JSON has `samples: 0` and zero percentile placeholders.
The existing `latency` summary in stats and gain uses the total series.

## Read-only dashboard

Start a normal registered proxy, then run `tokenfold dashboard` under the
same user and data directory. Open one of the printed URLs in your browser.
The command does not open a browser or start a proxy. `tokenfold dashboard --json`
prints an array of URLs, or `[]` if none qualify.

Discovery checks up to four local registry candidates, verifies their live
identity and dashboard support, and rechecks the held run record. Older,
stateless and Unix-socket proxies are not listed. With a known loopback TCP
address you can visit `/dashboard` directly.

The page shows retained token counts, current process counters and selected
effective settings. Reload for a new snapshot. It contains no scripts,
external assets, prompt content or request identifiers. The dashboard, its
stylesheet and `GET /config` require loopback TCP and the control-route
Host and origin checks. Do not expose them through a reverse proxy.

`/config` returns only the settings shown on the page. It omits credentials,
paths, headers and upstream addresses. Edit `tokenfold.toml` and restart the
proxy to change settings; CLI and environment overrides still apply.

## Local process and ledger counts

On loopback TCP, `GET /stats?window=7d` adds these fields to the existing
summary. The response is not cacheable. The optional window applies to the
summary and breakdowns, not to process or lifetime counts.

- `process.requests_processed` counts non-control jobs processed by workers.
  `queue_rejected` counts full-queue refusals. Both use the same counters as
  `/metrics`.
- `process.refused_locally` counts local error decisions before upstream
  dispatch, including parsing, admission, queue, upload and control-route
  refusals. It does not prove the client received the reply.
  `process.upstream_429` counts final upstream 429 responses, not intermediate
  attempts that were retried. These counters overlap with worker or queue
  counts; do not add them to estimate traffic. They restart with the process
  and work without a ledger.
- `lifetime` counts all retained ledger rows, including other writers sharing
  that ledger. Retention and reset affect these totals. `by_model` and
  `by_client` use the [gain labels](gain.md#compare-models-or-clients).
  Check `ledger_status` first: when analytics is `disabled` or the file is
  `unavailable`, zero totals and empty groups do not mean zero activity.

The existing summary can include individual ledger rows. Keep it private;
use [daily history](gain.md) for aggregate-only output.
