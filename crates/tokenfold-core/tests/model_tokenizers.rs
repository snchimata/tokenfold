use tokenfold_core::{
    CompressionInput, CompressionPolicy, compress,
    models::{ModelProvider, model_for_id},
    token_estimator::{TokenEstimator, for_model},
};

const MODEL_ID: &str = "HuggingFaceTB/SmolLM2-135M-Instruct";
const REQUEST: &[u8] =
    br#"{"model":"HuggingFaceTB/SmolLM2-135M-Instruct","messages":[{"role":"user","content":"Hello 00012345!"}]}"#;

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
    assert_eq!(
        estimator.count_bytes_until(&[b'9'; 65_537], &mut || false),
        None
    );
}
