// Shared by the C13 Core tests and the compression benchmark; not part of the library API.
use serde_json::Value;

pub(super) const PRUNING_ERROR_IDS: [usize; 10] = [14, 106, 349, 601, 782, 907, 943, 967, 993, 997];

pub(super) fn thousand_pruning_rows() -> Vec<Value> {
    let detail = "Queue scan finished with complete original evidence for item 42. ".repeat(4);
    let mut items: Vec<Value> = (0..1000)
        .map(|id| serde_json::json!({"id":id,"success":true,"error_count":0,"detail":detail}))
        .collect();
    items[14]["success"] = false.into();
    items[106]["status_code"] = 503.into();
    items[349]["error_count"] = 2.into();
    items[601]["severity"] = "ERROR".into();
    items[782]["failed"] = true.into();
    items[907]["status"] = "failed".into();
    items[943]["isError"] = true.into();
    items[967]["is_error"] = true.into();
    items[993]["error"] = serde_json::json!({"message":"failed to load item"});
    items[997]["errors"] = serde_json::json!([{"message":"failed to read source"}]);
    items
}

#[cfg(feature = "tiktoken")]
pub(super) fn assert_preview_gate() {
    use std::time::Duration;
    let p95 = measure_request_modes(&[(core_under_test::Fidelity::Reversible, true)], 3)
        .expect("the reversible preview must be measured");
    let passed = p95 < Duration::from_millis(20);
    println!(
        "{}",
        serde_json::json!({
            "profile": "c13-preview",
            "p95_ms": p95.as_secs_f64() * 1_000.0,
            "p95_limit_ms": 20,
            "passed": passed,
        }),
    );
    assert!(passed, "warmed Core reversible preview p95: {p95:?}");
}

#[cfg(feature = "tiktoken")]
pub(super) fn measure_request_modes(
    modes: &[(core_under_test::Fidelity, bool)],
    durable_samples: usize,
) -> Option<std::time::Duration> {
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };

    use core_under_test::{
        CompressionInput, CompressionPolicy, Fidelity, Representation,
        budget::LossyPath,
        compress_with_estimator,
        retrieval_store::{RetrievalOutcome, RetrievalStore},
    };

    let estimator = core_under_test::token_estimator::TiktokenEstimator::o200k_base().unwrap();
    let items = thousand_pruning_rows();
    let input = serde_json::to_vec(&serde_json::json!({"items":items})).unwrap();
    let temp = std::env::temp_dir().canonicalize().unwrap();
    let mut preview_p95 = None;
    for &(fidelity, preview) in modes {
        let persists = fidelity == Fidelity::Reversible && !preview;
        assert!(!persists || (1..=21).contains(&durable_samples));
        let mut times = vec![Duration::ZERO; if persists { durable_samples } else { 9 }];
        let mut repeated = Vec::with_capacity(durable_samples);
        let mut restored_rows = None;
        let mut warmup = Duration::ZERO;
        for (sample, elapsed) in std::iter::once(&mut warmup).chain(&mut times).enumerate() {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = temp.join(format!(
                "tokenfold-c13-probe-{}-{nonce}",
                std::process::id()
            ));
            let mut first = None;
            for repeat in 0..=usize::from(persists) {
                let policy = CompressionPolicy::builder()
                    .representation(Representation::Json)
                    // Measure the pruning route, not competing lossless dictionary transforms.
                    .disable("json_field_fold")
                    .disable("json_value_dict")
                    .fidelity(fidelity)
                    .allow_unrecoverable(fidelity == Fidelity::Lossy)
                    .lossy(LossyPath::Heuristic)
                    .lossy_ratio(0.0)
                    .preview(preview)
                    .retrieval_store_handle(Arc::new(RetrievalStore::filesystem(&root)))
                    .build()
                    .unwrap();
                let request = CompressionInput::json(input.clone());
                let start = Instant::now();
                let result = compress_with_estimator(request, &policy, &estimator).unwrap();
                let duration = start.elapsed();
                drop(policy);
                if repeat == 0 {
                    *elapsed = duration;
                    if persists {
                        first = Some(result.bytes.clone());
                    }
                } else {
                    assert_eq!(first.as_ref(), Some(&result.bytes));
                    if sample != 0 {
                        repeated.push(duration);
                    }
                }
                assert!(result.report.estimator.is_exact);
                let output: Value = serde_json::from_slice(&result.bytes).unwrap();
                let rows = output["items"].as_array().unwrap();
                let live: Vec<_> = rows
                    .iter()
                    .filter(|row| row.get("$tf_ref").is_none())
                    .collect();
                assert!(
                    live.len() <= 20,
                    "pruning did not apply: {fidelity:?}, preview={preview}"
                );
                for id in PRUNING_ERROR_IDS {
                    assert!(live.contains(&&items[id]), "removed failure {id}");
                }
                let pruning = result.report.pruning.unwrap();
                assert!(pruning.applied);
                assert_eq!(pruning.pruned_items + live.len(), items.len());
                if fidelity == Fidelity::Reversible {
                    assert_eq!(rows.len(), items.len());
                    let store = RetrievalStore::filesystem(&root);
                    let mut restored = 0;
                    for (row, original) in rows.iter().zip(&items) {
                        let Some(marker) = row.get("$tf_ref") else {
                            assert_eq!(row, original);
                            continue;
                        };
                        let fetched = store.retrieve(
                            marker["hash"].as_str().unwrap(),
                            marker["namespace"].as_str().unwrap(),
                        );
                        if preview {
                            assert!(!matches!(fetched, RetrievalOutcome::Found(_)));
                        } else {
                            assert_eq!(
                                fetched,
                                RetrievalOutcome::Found(serde_json::to_vec(original).unwrap())
                            );
                            restored += 1;
                        }
                    }
                    if persists {
                        assert_eq!(restored, pruning.pruned_items);
                        assert!(restored_rows.is_none_or(|previous| previous == restored));
                        restored_rows = Some(restored);
                    }
                } else {
                    assert_eq!(rows.len(), live.len());
                }
                assert_eq!(root.exists(), persists);
            }
            if persists {
                assert_eq!(root.canonicalize().unwrap(), root);
                std::fs::remove_dir_all(root).unwrap();
            }
        }
        times.sort_unstable();
        eprintln!(
            "C13 Core: {fidelity:?} preview={preview}, {} bytes, {} samples, median={:?}, max={:?}",
            input.len(),
            times.len(),
            times[times.len() / 2],
            times[times.len() - 1]
        );
        let p95 = times[(times.len() * 95).div_ceil(100) - 1];
        if preview {
            preview_p95 = Some(p95);
        }
        if persists {
            assert_eq!(repeated.len(), times.len());
            repeated.sort_unstable();
            let repeat_p95 = repeated[(repeated.len() * 95).div_ceil(100) - 1];
            println!(
                "{}",
                serde_json::json!({
                    "profile": "c13-durable",
                    "input_bytes": input.len(),
                    "samples_ms": times.iter().map(|time| time.as_secs_f64() * 1_000.0).collect::<Vec<_>>(),
                    "p95_ms": p95.as_secs_f64() * 1_000.0,
                    "republish_samples_ms": repeated.iter().map(|time| time.as_secs_f64() * 1_000.0).collect::<Vec<_>>(),
                    "republish_p95_ms": repeat_p95.as_secs_f64() * 1_000.0,
                    "reopened_store_verified": true,
                    "restored_rows_per_call": restored_rows.expect("at least one durable sample"),
                    "publication_and_restoration_verified": true,
                }),
            );
        }
    }
    preview_p95
}
