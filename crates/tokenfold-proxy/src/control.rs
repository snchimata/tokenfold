//! Per-process statistics and Prometheus metrics. The only label is a fixed histogram bound.

use std::fmt::Write as _;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

const REQUEST_BOUNDS: [f64; 7] = [0.01, 0.025, 0.05, 0.1, 0.25, 1.0, 5.0];
const TRANSFORM_BOUNDS: [f64; 7] = [0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25];
const SAVINGS_BOUNDS: [f64; 7] = [0.0, 0.05, 0.1, 0.25, 0.5, 0.75, 1.0];

#[derive(Default)]
pub(crate) struct Metrics(Mutex<Snapshot>);

#[derive(Clone, Copy, Default)]
struct Snapshot {
    queue_rejected: u64,
    refused_locally: u64,
    upstream_429: u64,
    request: Histogram,
    transform: Histogram,
    savings: Histogram,
}

#[derive(Clone, Copy, Default)]
struct Histogram {
    bins: [u64; 7],
    count: u64,
    sum: f64,
}

impl Histogram {
    fn sample(&mut self, bounds: &[f64; 7], value: f64) {
        if let Some(index) = bounds.iter().position(|&bound| value <= bound) {
            self.bins[index] = self.bins[index].saturating_add(1);
        }
        self.count = self.count.saturating_add(1);
        self.sum += value;
    }

    fn render(&self, out: &mut String, name: &str, help: &str, bounds: &[f64; 7]) {
        writeln!(out, "# HELP {name} {help}\n# TYPE {name} histogram").unwrap();
        let mut cumulative = 0_u64;
        for (bound, count) in bounds.iter().zip(self.bins) {
            cumulative = cumulative.saturating_add(count);
            writeln!(out, "{name}_bucket{{le=\"{bound}\"}} {cumulative}").unwrap();
        }
        writeln!(
            out,
            "{name}_bucket{{le=\"+Inf\"}} {}\n{name}_sum {}\n{name}_count {}",
            self.count, self.sum, self.count,
        )
        .unwrap();
    }
}

impl Metrics {
    fn lock(&self) -> MutexGuard<'_, Snapshot> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn record_request(&self, elapsed: Duration) {
        self.lock()
            .request
            .sample(&REQUEST_BOUNDS, elapsed.as_secs_f64());
    }

    pub(crate) fn record_refusal(&self) {
        let mut state = self.lock();
        state.refused_locally = state.refused_locally.saturating_add(1);
    }

    pub(crate) fn record_upstream_429(&self) {
        let mut state = self.lock();
        state.upstream_429 = state.upstream_429.saturating_add(1);
    }

    pub(crate) fn process(&self) -> serde_json::Value {
        let state = *self.lock();
        serde_json::json!({
            "requests_processed": state.request.count,
            "queue_rejected": state.queue_rejected,
            "refused_locally": state.refused_locally,
            "upstream_429": state.upstream_429,
        })
    }

    pub(crate) fn record_queue_rejection(&self) {
        let mut state = self.lock();
        state.queue_rejected = state.queue_rejected.saturating_add(1);
    }

    pub(crate) fn record_preparation(
        &self,
        transform_micros: Option<u64>,
        tokens: Option<(usize, usize)>,
    ) {
        let savings = tokens.and_then(|(before, after)| {
            (before > 0).then(|| before.saturating_sub(after) as f64 / before as f64)
        });
        if transform_micros.is_none() && savings.is_none() {
            return;
        }
        let mut state = self.lock();
        if let Some(micros) = transform_micros {
            state.transform.sample(
                &TRANSFORM_BOUNDS,
                Duration::from_micros(micros).as_secs_f64(),
            );
        }
        if let Some(ratio) = savings {
            state.savings.sample(&SAVINGS_BOUNDS, ratio);
        }
    }

    pub(crate) fn render(&self, queue_depth: usize) -> String {
        let state = *self.lock();
        let mut out = String::new();
        for (name, help, value) in [
            (
                "tokenfold_proxy_requests_processed_total",
                "Non-control requests processed by a proxy worker.",
                state.request.count,
            ),
            (
                "tokenfold_proxy_queue_rejected_total",
                "Requests rejected because the proxy worker queue was full.",
                state.queue_rejected,
            ),
        ] {
            writeln!(
                out,
                "# HELP {name} {help}\n# TYPE {name} counter\n{name} {value}"
            )
            .unwrap();
        }
        writeln!(
            out,
            "# HELP tokenfold_proxy_queue_depth Requests waiting for a worker.\n\
             # TYPE tokenfold_proxy_queue_depth gauge\n\
             tokenfold_proxy_queue_depth {queue_depth}"
        )
        .unwrap();
        state.request.render(
            &mut out,
            "tokenfold_proxy_request_duration_seconds",
            "Non-control worker processing duration in seconds, excluding queue wait.",
            &REQUEST_BOUNDS,
        );
        state.transform.render(
            &mut out,
            "tokenfold_proxy_local_transform_duration_seconds",
            "Measured local provider request preparation time in seconds.",
            &TRANSFORM_BOUNDS,
        );
        state.savings.render(
            &mut out,
            "tokenfold_proxy_local_token_savings_ratio",
            "Nonnegative savings fraction from exact local token counts for non-observe preparations, not delivery or billing.",
            &SAVINGS_BOUNDS,
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_render_cumulative_inclusive_buckets_and_skip_unknown_measurements() {
        let metrics = Metrics::default();
        metrics.record_preparation(None, None);
        metrics.record_preparation(None, Some((0, 0)));
        metrics.record_preparation(Some(1_000), Some((100, 100)));
        metrics.record_preparation(Some(2_000), Some((100, 75)));
        metrics.record_preparation(Some(500_000), Some((100, 105)));
        metrics.record_request(Duration::from_millis(25));
        metrics.record_queue_rejection();
        let text = metrics.render(3);
        for expected in [
            "tokenfold_proxy_requests_processed_total 1",
            "tokenfold_proxy_queue_rejected_total 1",
            "# TYPE tokenfold_proxy_queue_depth gauge",
            "tokenfold_proxy_queue_depth 3",
            "tokenfold_proxy_request_duration_seconds_bucket{le=\"0.01\"} 0",
            "tokenfold_proxy_request_duration_seconds_bucket{le=\"0.025\"} 1",
            "tokenfold_proxy_local_transform_duration_seconds_bucket{le=\"0.001\"} 1",
            "tokenfold_proxy_local_transform_duration_seconds_bucket{le=\"0.005\"} 2",
            "tokenfold_proxy_local_transform_duration_seconds_bucket{le=\"0.25\"} 2",
            "tokenfold_proxy_local_transform_duration_seconds_bucket{le=\"+Inf\"} 3",
            "tokenfold_proxy_local_transform_duration_seconds_sum 0.503",
            "tokenfold_proxy_local_transform_duration_seconds_count 3",
            "tokenfold_proxy_local_token_savings_ratio_bucket{le=\"0\"} 2",
            "tokenfold_proxy_local_token_savings_ratio_bucket{le=\"0.1\"} 2",
            "tokenfold_proxy_local_token_savings_ratio_bucket{le=\"0.25\"} 3",
            "tokenfold_proxy_local_token_savings_ratio_bucket{le=\"+Inf\"} 3",
            "tokenfold_proxy_local_token_savings_ratio_sum 0.25",
            "tokenfold_proxy_local_token_savings_ratio_count 3",
        ] {
            assert!(
                text.lines().any(|line| line == expected),
                "missing {expected:?}\n{text}"
            );
        }
    }
}
