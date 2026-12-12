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
already-built debug proxy. To repeat it locally, pass your built binary
(use `.exe` on Windows):

```sh
python3 scripts/test_observability_recipes.py target/debug/tokenfold-proxy
```

The check starts a stateless loopback proxy on an OS-assigned port and compares
dashboard metric selectors with a real scrape. If `promtool` is already
available, pass `--promtool /path/to/promtool` to lint the same scrape. The
check does not launch Grafana or a Collector, or evaluate PromQL.
