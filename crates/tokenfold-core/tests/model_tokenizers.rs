use tokenfold_core::{
    CompressionInput, CompressionPolicy, compress,
    models::{ModelProvider, model_for_id},
    token_estimator::{TokenEstimator, for_model},
};

const MODEL_ID: &str = "HuggingFaceTB/SmolLM2-135M-Instruct";
const REQUEST: &[u8] =
    br#"{"model":"HuggingFaceTB/SmolLM2-135M-Instruct","messages":[{"role":"user","content":"Hello 00012345!"}]}"#;

#[cfg(feature = "tiktoken")]
#[test]
fn provider_default_counter_does_not_certify_an_unidentified_model() {
    use tokenfold_core::token_estimator::configured_estimator;
    use tokenfold_core::{InputFormat, compress_with_estimator};

    let policy = CompressionPolicy::builder()
        .target_tokens(4096)
        .require_target(true)
        .build()
        .unwrap();
    let fallback = configured_estimator();
    for payload in [
        br#"{"model":"unregistered-tokenizer","messages":[{"role":"user","content":"hello"}]}"#
            .as_slice(),
        br#"{"messages":[{"role":"user","content":"hello"}]}"#,
        br#"{"model":"gpt-4o","model":"gpt-4.1","messages":[{"role":"user","content":"hello"}]}"#,
    ] {
        for format in [InputFormat::Auto, InputFormat::OpenAiJson] {
            let report = compress(
                CompressionInput {
                    format,
                    bytes: payload.to_vec(),
                },
                &policy,
            )
            .unwrap()
            .report;
            assert_eq!(report.original_tokens, fallback.count_bytes(payload));
            assert_eq!(report.estimator.backend, fallback.info().backend);
            assert!(!report.estimator.is_exact, "{payload:?}");
            assert!(!report.meets_exact_target());
        }
        for output in [
            compress(CompressionInput::json(payload), &policy).unwrap(),
            compress_with_estimator(CompressionInput::openai_json(payload), &policy, fallback)
                .unwrap(),
        ] {
            assert!(output.report.meets_exact_target());
        }
    }
    let registered = br#"{"model":"gpt-4o","messages":[{"role":"user","content":"hello"}]}"#;
    assert!(
        compress(CompressionInput::openai_json(registered), &policy)
            .unwrap()
            .report
            .meets_exact_target()
    );
}

#[cfg(any(feature = "tiktoken", feature = "hf-tokenizer"))]
fn calibration_holdout() -> Vec<(&'static str, String, usize)> {
    serde_json::from_str(include_str!("fixtures/smollm2-calibration.json")).unwrap()
}

#[test]
fn an_exhausted_model_reserve_is_unreachable_even_with_an_estimator() {
    let payload = br#"{"model":"claude-sonnet-4-6","system":"keep","messages":[]}"#;
    let policy = CompressionPolicy::builder()
        .reserve_output_tokens(1_000_000)
        .build()
        .unwrap();
    let output = compress(CompressionInput::anthropic_json(payload), &policy).unwrap();
    assert!(!output.report.estimator.is_exact);
    let budget = output.report.budget.unwrap();
    assert_eq!(budget.target_tokens, Some(0));
    assert_eq!(
        budget.status,
        tokenfold_core::report::BudgetStatus::Unreachable
    );
    assert_eq!(output.bytes, payload);
}

#[test]
fn registry_and_compression_report_the_actual_smollm2_count_basis() {
    let model = model_for_id(ModelProvider::OpenAi, MODEL_ID)
        .unwrap()
        .expect("the model must be registered by its exact published alias");
    assert_eq!(model.context_tokens, 8192);
    assert!(
        model_for_id(ModelProvider::Anthropic, MODEL_ID)
            .unwrap()
            .is_none()
    );
    let estimator = for_model(Some(model));
    let report = compress(
        CompressionInput::openai_json(REQUEST),
        &CompressionPolicy::builder().build().unwrap(),
    )
    .unwrap()
    .report;
    assert_eq!(report.estimator, estimator.info());
    assert_eq!(report.original_tokens, estimator.count_bytes(REQUEST));
    if cfg!(feature = "hf-tokenizer") {
        assert_eq!(report.original_tokens, 44);
        assert_eq!(report.estimator.backend, "huggingface");
        assert!(report.estimator.is_exact);
    } else {
        assert!(!report.estimator.is_exact);
    }
    let hard = CompressionPolicy::builder()
        .target_tokens(1024)
        .require_target(true)
        .build()
        .unwrap();
    let hard_report = compress(CompressionInput::openai_json(REQUEST), &hard)
        .unwrap()
        .report;
    assert!(hard_report.compressed_tokens < 1024);
    assert_eq!(
        hard_report.meets_exact_target(),
        cfg!(feature = "hf-tokenizer")
    );
}

#[cfg(all(feature = "tiktoken", not(feature = "hf-tokenizer")))]
#[test]
fn smollm2_fallback_reduces_holdout_error_and_keeps_an_identifiable_basis() {
    use tokenfold_core::token_estimator::{configured_estimator, matching_estimator};

    let estimator = for_model(model_for_id(ModelProvider::OpenAi, MODEL_ID).unwrap());
    let base = configured_estimator();
    let mut errors = std::collections::BTreeMap::<&str, (usize, usize)>::new();
    for (group, text, reference) in calibration_holdout() {
        let bytes = text.as_bytes();
        let old = base.count_bytes(bytes);
        let new = estimator.count_bytes(bytes);
        let (before, after) = errors.entry(group).or_default();
        *before += old.abs_diff(reference);
        *after += new.abs_diff(reference);
        if !bytes.iter().any(u8::is_ascii_digit) {
            assert_eq!(new, old, "digit-free control {text:?}");
        }
    }
    let (before, after) = errors
        .values()
        .fold((0, 0), |(before, after), (a, b)| (before + a, after + b));
    eprintln!("SmolLM2 holdout absolute errors: {errors:?}; total {before} -> {after}");
    assert!(after * 2 < before, "held-out total error did not halve");
    for (group, (old, new)) in errors {
        assert!(new <= old, "{group} holdout error regressed");
    }
    let digits = "0987654321".repeat(1000);
    assert_eq!(base.count_bytes(digits.as_bytes()), 3334);
    assert_eq!(estimator.count_bytes(digits.as_bytes()), 10_000);

    let info = estimator.info();
    assert!(!info.is_exact);
    assert_ne!(info.backend, base.info().backend);
    let restored = matching_estimator(&info).unwrap();
    let text = b"retrying 0123456789 after 5000ms";
    let expected = estimator.count_bytes(text);
    assert_eq!(restored.count_bytes(text), expected);
    assert_eq!(
        estimator.count_bytes_until(text, &mut || false),
        Some(expected)
    );
    assert_eq!(estimator.count_bytes_until(text, &mut || true), None);
}

#[cfg(feature = "hf-tokenizer")]
#[test]
fn smollm2_matches_the_pinned_python_reference_without_padding_or_truncation() {
    use tokenfold_core::{retrieval_store::hex_sha256, token_estimator::matching_estimator};

    assert_eq!(
        hex_sha256(include_bytes!("../tokenizers/smollm2-135m-instruct.json")),
        "9ca9acddb6525a194ec8ac7a87f24fbba7232a9a15ffa1af0c1224fcd888e47c"
    );
    let model = model_for_id(ModelProvider::OpenAi, MODEL_ID).unwrap();
    let estimator = for_model(model);
    let matching = matching_estimator(&estimator.info()).expect("the same revision is available");
    for (text, expected) in [
        ("", 0),
        ("Hello, world!", 4),
        ("こんにちは世界 😊", 16),
        ("Mi casa es su casa.", 8),
        ("<|im_start|>assistant\nhello<|im_end|>", 6),
        ("00012345", 8),
        ("\n  line\t  more\r\n", 6),
    ] {
        assert_eq!(estimator.count_bytes(text.as_bytes()), expected, "{text:?}");
        assert_eq!(matching.count_bytes(text.as_bytes()), expected, "{text:?}");
    }
    assert_eq!(
        estimator.count_bytes("1234567890".repeat(1000).as_bytes()),
        10_000
    );
    for (_, text, reference) in calibration_holdout() {
        assert_eq!(
            estimator.count_bytes(text.as_bytes()),
            reference,
            "{text:?}"
        );
    }
    #[cfg(feature = "tiktoken")]
    {
        let archive = tokenfold_core::report::EstimatorInfo {
            backend: "smollm2_estimate_v1".into(),
            model: Some("o200k_base".into()),
            is_exact: false,
        };
        let earlier = matching_estimator(&archive).expect("default archives remain reproducible");
        assert_eq!(earlier.info(), archive);
        assert_eq!(earlier.count_bytes(b"101001"), 6);
    }
    assert_eq!(
        estimator.count_bytes_until(&[b'9'; 65_537], &mut || false),
        None
    );
}
