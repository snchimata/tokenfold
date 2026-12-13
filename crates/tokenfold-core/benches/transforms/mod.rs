//! Positive cases for the mode matrix plus mandatory redaction.
mod logs;
mod native;
mod structured;

use super::{CompressionInput, CompressionPolicy, hex_sha256, json, measure_checked};
use std::collections::{BTreeMap, BTreeSet};
use tokenfold_core::{modes::ALL_ENTRIES, report::TransformStatus};

struct Case {
    id: &'static str,
    input: Vec<u8>,
    make: fn(Vec<u8>) -> CompressionInput,
    policy: CompressionPolicy,
}

pub(super) fn run(limits: BTreeMap<String, f64>) {
    const SAMPLES: usize = 21;
    let required: BTreeSet<_> = ALL_ENTRIES
        .iter()
        .map(|e| e.transform_id.as_str())
        .chain(["secret_redaction"])
        .collect();
    let cases = [structured::cases(), native::cases(), logs::cases()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    assert_eq!(cases.len(), required.len(), "one fixture per transform");
    assert_eq!(
        cases.iter().map(|case| case.id).collect::<BTreeSet<_>>(),
        required
    );
    assert_eq!(
        limits.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        required
    );
    #[cfg(feature = "tiktoken")]
    let reference = tiktoken_rs::o200k_base().expect("pinned reference encoding");
    #[cfg(feature = "tiktoken")]
    let count = |bytes: &[u8]| {
        Some(
            reference
                .encode_with_special_tokens(std::str::from_utf8(bytes).unwrap())
                .len(),
        )
    };
    #[cfg(not(feature = "tiktoken"))]
    let count = |_: &[u8]| None::<usize>;
    let mut results = BTreeMap::new();
    let mut passed = true;
    for Case {
        id,
        input,
        make,
        policy,
    } in cases
    {
        let limit = limits[id];
        assert!(limit.is_finite() && limit > 0.0);
        let original = count(&input);
        let mut applied = 0;
        let mut exact = true;
        let (timing, report) = measure_checked(&input, make, SAMPLES, &policy, |output| {
            // Reference counting and coverage checks stay outside the timed interval.
            exact &= output.report.estimator.is_exact
                && original == Some(output.report.original_tokens)
                && count(&output.bytes) == Some(output.report.compressed_tokens);
            if output.bytes != input
                && (id == "secret_redaction"
                    || output.report.compressed_tokens < output.report.original_tokens)
                && output
                    .report
                    .transforms
                    .iter()
                    .any(|t| t.id == id && t.status == TransformStatus::Applied)
            {
                applied += 1;
            }
        });
        let ok = applied == SAMPLES && exact && timing.p95_ms <= limit;
        passed &= ok;
        results.insert(id, json!({
            "passed": ok, "applied": applied, "exact": exact,
            "input_bytes": input.len(), "input_sha256": hex_sha256(&input),
            "original_tokens": report.original_tokens, "compressed_tokens": report.compressed_tokens,
            "estimator": report.estimator, "p95_limit_ms": limit,
            "p50_ms": timing.p50_ms, "p95_ms": timing.p95_ms,
            "latency_samples_ms": timing.latency_samples_ms,
        }));
        if !ok {
            eprintln!(
                "{id}: {} of {SAMPLES} applied, p95 {:.3} ms, ceiling {limit} ms, exact {exact}",
                applied, timing.p95_ms
            );
        }
    }
    println!(
        "{}",
        json!({"schema_version":"1.0","profile":"mode_transforms","samples":SAMPLES,
        "passed":passed, "cases":results})
    );
    if !passed {
        std::process::exit(1);
    }
}
