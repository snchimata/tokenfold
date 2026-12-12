//! End-to-end pipeline scenarios. Unlike `golden.rs`
//! (byte-exact single-transform fixtures) and the inline unit tests (isolated module
//! behavior), these exercise `compress`/`compress_with_estimator` as a whole.

use tokenfold_core::status::Status;
use tokenfold_core::{CompressionInput, CompressionPolicy, InputFormat, Preset};

#[test]
fn compressor_allowlist_narrows_pipeline_without_disabling_redaction() {
    let raw = br#"{ "key": "sk-TESTONLY0123456789abcdefghijkl", "items": [1,2] }"#;
    let minify = vec!["json_minify".to_string()];
    let builder = CompressionPolicy::builder()
        .restrict_compressors(&minify)
        .unwrap();
    let minified = tokenfold_core::compress(
        CompressionInput::json(raw),
        &builder.clone().build().unwrap(),
    )
    .unwrap();
    assert_eq!(
        minified.bytes,
        br#"{"key":"[REDACTED:api_key]","items":[1,2]}"#
    );

    let restricted = builder
        .restrict_compressors(&["json_field_fold".to_string()])
        .unwrap()
        .build()
        .unwrap();
    let unminified = tokenfold_core::compress(CompressionInput::json(raw), &restricted).unwrap();
    assert_eq!(
        unminified.bytes,
        br#"{ "key": "[REDACTED:api_key]", "items": [1,2] }"#
    );
    assert_eq!(unminified.report.transforms.len(), 1);
}

#[test]
fn unknown_compressor_ids_are_config_errors() {
    use tokenfold_core::TokenFoldError;
    assert!(matches!(
        CompressionPolicy::builder().disable("typo").build(),
        Err(TokenFoldError::ConfigError(_))
    ));
    assert!(matches!(
        CompressionPolicy::builder().restrict_compressors(&["typo".to_string()]),
        Err(TokenFoldError::ConfigError(_))
    ));
}

#[test]
fn zero_deadline_skips_optional_transforms_but_redacts() {
    let raw = br#"{ "key": "sk-TESTONLY0123456789abcdefghijkl", "items": [1,2] }"#;
    let policy = CompressionPolicy::builder().deadline_ms(0).build().unwrap();
    let output = tokenfold_core::compress(CompressionInput::json(raw), &policy).unwrap();
    assert_eq!(
        output.bytes,
        br#"{ "key": "[REDACTED:api_key]", "items": [1,2] }"#
    );
    assert_eq!(output.report.transforms.len(), 1);
    assert_eq!(output.report.transforms[0].id, "secret_redaction");
    assert_eq!(output.report.bypass.unwrap().reason, "deadline");
    assert_eq!(output.report.output_encoding, "json");
}

#[test]
fn compression_deadline_inherits_a_batch_start_that_already_elapsed() {
    use std::time::{Duration, Instant};
    let raw = br#"{ "items": [1, 2] }"#;
    let policy = CompressionPolicy::builder()
        .deadline_ms(100)
        .build()
        .unwrap();
    let old_start = Instant::now() - Duration::from_millis(101);
    let output =
        tokenfold_core::pipeline::compress_since(CompressionInput::json(raw), &policy, old_start)
            .unwrap();
    assert_eq!(output.bytes, raw);
    assert_eq!(output.report.bypass.unwrap().reason, "deadline");
}

#[test]
fn deadline_does_not_substitute_json_for_an_explicit_toon_encoding() {
    let raw = br#"{ "items": [{"id":1},{"id":2}] }"#;
    let policy = CompressionPolicy::builder()
        .deadline_ms(0)
        .encoding(tokenfold_core::OutputEncoding::Toon)
        .build()
        .unwrap();
    let output = tokenfold_core::compress(CompressionInput::json(raw), &policy).unwrap();
    assert_eq!(output.report.output_encoding, "toon");
    assert_eq!(output.report.bypass.unwrap().reason, "deadline");
    let decoded =
        tokenfold_core::decode(&output.bytes, tokenfold_core::DecodeFormat::Toon).unwrap();
    let json = |bytes| serde_json::from_slice::<serde_json::Value>(bytes).unwrap();
    assert_eq!(json(&decoded), json(raw));
}

#[test]
fn spent_positive_toon_deadline_refuses_output_and_does_not_store_an_original() {
    use std::time::{Duration, Instant};
    let store = std::env::temp_dir().join(format!("tokenfold-toon-late-{}", std::process::id()));
    let policy = CompressionPolicy::builder()
        .deadline_ms(25)
        .encoding(tokenfold_core::OutputEncoding::Toon)
        .store_originals(true)
        .retrieval_store_path(Some(store.clone()))
        .build()
        .unwrap();
    let result = tokenfold_core::pipeline::compress_since(
        CompressionInput::json(br#"{ "items": [{"id":1},{"id":2}] }"#),
        &policy,
        Instant::now() - Duration::from_millis(30),
    );
    assert!(
        matches!(result, Err(tokenfold_core::TokenFoldError::InvalidInput(message)) if message.contains("TOON") && message.contains("deadline"))
    );
    assert!(!store.exists());
}

#[test]
fn timed_toon_checks_the_clock_before_json_validation() {
    use std::time::{Duration, Instant};
    use tokenfold_core::{Fidelity, OutputEncoding, Representation, TokenFoldError};

    let policy = CompressionPolicy::builder()
        .deadline_ms(1000)
        .fidelity(Fidelity::Lossless)
        .representation(Representation::Json)
        .encoding(OutputEncoding::Toon)
        .build()
        .unwrap();
    for raw in [br#"{"data":[1,]}"#.as_slice(), br#"{"contents":[1,]}"#] {
        let rejected = |start| {
            tokenfold_core::pipeline::compress_since(CompressionInput::json(raw), &policy, start)
        };
        assert!(matches!(
            rejected(Instant::now() - Duration::from_secs(2)),
            Err(TokenFoldError::InvalidInput(message)) if message.contains("TOON") && message.contains("deadline")
        ));
        assert!(matches!(
            rejected(Instant::now()),
            Err(TokenFoldError::InvalidInput(message)) if message.contains("invalid JSON")
        ));
    }
}

#[test]
fn timed_toon_auto_routing_honors_the_same_deadline_and_format_rules() {
    use std::time::{Duration, Instant};
    use tokenfold_core::token_estimator::ByteHeuristicEstimator;
    use tokenfold_core::{Fidelity, OutputEncoding, Representation, TokenFoldError};

    let policy = CompressionPolicy::builder()
        .deadline_ms(1000)
        .fidelity(Fidelity::Lossless)
        .representation(Representation::Json)
        .encoding(OutputEncoding::Toon)
        .build()
        .unwrap();
    let run = |format, raw: &[u8], start| {
        tokenfold_core::pipeline::compress_since_with_estimator(
            CompressionInput {
                format,
                bytes: raw.to_vec(),
            },
            &policy,
            start,
            &ByteHeuristicEstimator,
        )
    };
    let chat = br#"{"messages":[{"role":"user","content":"hello"}]}"#;
    assert!(matches!(
        run(InputFormat::Auto, chat, Instant::now() - Duration::from_secs(2)),
        Err(TokenFoldError::InvalidInput(message)) if message.contains("TOON") && message.contains("deadline")
    ));
    let padded_provider = format!(
        "{}{}",
        " ".repeat(4097),
        r#"{"system":"keep","mess\u0061ges":[{"role":"user","content":"hello"}]}"#
    );
    for rejected in [
        chat.as_slice(),
        padded_provider.as_bytes(),
        br#"{"data":[1,]}"#,
        b"{\"data\":\"\xff\"}",
        b"42",
        b"diff --git a/a b/a\n",
    ] {
        assert!(matches!(
            run(InputFormat::Auto, rejected, Instant::now()),
            Err(TokenFoldError::InvalidInput(message)) if message.contains("only valid for generic JSON")
        ));
    }
    let data = br#" { "items": [{"id":1},{"id":2}] } "#;
    let auto = run(InputFormat::Auto, data, Instant::now()).unwrap();
    let explicit = run(InputFormat::Json, data, Instant::now()).unwrap();
    assert_eq!(auto.bytes, explicit.bytes);
    assert_eq!(auto.report.output_encoding, "toon");
    assert_eq!(auto.report.original_tokens, explicit.report.original_tokens);
    assert_eq!(
        auto.report.compressed_tokens,
        explicit.report.compressed_tokens
    );
}

#[test]
#[ignore = "manual release timing of explicit JSON admission with a positive TOON deadline"]
fn timed_toon_json_admission_probe() {
    use std::time::{Duration, Instant};
    use tokenfold_core::token_estimator::ByteHeuristicEstimator;
    use tokenfold_core::{Fidelity, OutputEncoding, Representation, TokenFoldError};

    let policy = CompressionPolicy::builder()
        .deadline_ms(25)
        .fidelity(Fidelity::Lossless)
        .representation(Representation::Json)
        .encoding(OutputEncoding::Toon)
        .build()
        .unwrap();
    let row = r#"{"id":123,"kind":"work","values":[1,2,3],"active":false}"#;
    let rows = format!("{row}{}", format!(",{row}").repeat(131_071));
    let mut worst = Duration::ZERO;
    for (format, key, copies) in [
        (InputFormat::Json, "data", 1),
        (InputFormat::Json, "contents", 1),
        (InputFormat::Auto, "data", 3),
    ] {
        let mut source = format!(r#"{{"{key}":["#);
        source.reserve((rows.len() + 1) * copies + 2);
        for i in 0..copies {
            if i != 0 {
                source.push(',');
            }
            source.push_str(&rows);
        }
        source.push_str("]}");
        for _ in 0..3 {
            let input = CompressionInput {
                format,
                bytes: source.as_bytes().to_vec(),
            };
            let start = Instant::now();
            let result = tokenfold_core::pipeline::compress_since_with_estimator(
                input,
                &policy,
                start,
                &ByteHeuristicEstimator,
            );
            let elapsed = start.elapsed();
            assert!(matches!(
                result,
                Err(TokenFoldError::InvalidInput(message)) if message.contains("TOON") && message.contains("deadline")
            ));
            println!(
                "{format:?} {key} bytes={} refused_us={}",
                source.len(),
                elapsed.as_micros()
            );
            worst = worst.max(elapsed);
        }
    }
    assert!(worst <= Duration::from_micros(27_500), "{worst:?}");
}

#[test]
#[ignore = "manual release timing of the escaped workflow screening fallback"]
fn timed_toon_workflow_screen_probe() {
    use std::time::{Duration, Instant};
    use tokenfold_core::token_estimator::ByteHeuristicEstimator;
    use tokenfold_core::{Fidelity, OutputEncoding, Representation, TokenFoldError};

    let policy = CompressionPolicy::builder()
        .deadline_ms(25)
        .fidelity(Fidelity::Lossless)
        .representation(Representation::Json)
        .encoding(OutputEncoding::Toon)
        .build()
        .unwrap();
    // The slash escape triggers decoded-content screening, but this is not a workflow tag.
    let row = r#"{"id":123,"kind":"<\/section>","values":[1,2,3],"active":false}"#;
    let source = format!("[{row}{}]", format!(",{row}").repeat(32_767));
    let mut worst = Duration::ZERO;
    for _ in 0..3 {
        let input = CompressionInput::json(source.as_bytes());
        let start = Instant::now();
        let result = tokenfold_core::pipeline::compress_since_with_estimator(
            input,
            &policy,
            start,
            &ByteHeuristicEstimator,
        );
        let elapsed = start.elapsed();
        assert!(matches!(
            result,
            Err(TokenFoldError::InvalidInput(message)) if message.contains("TOON") && message.contains("deadline")
        ));
        println!("bytes={} refused_us={}", source.len(), elapsed.as_micros());
        worst = worst.max(elapsed);
    }
    assert!(worst <= Duration::from_micros(27_500), "{worst:?}");
}

#[test]
fn timed_toon_refuses_an_unavailable_checked_original_count() {
    use std::cell::Cell;
    use tokenfold_core::report::EstimatorInfo;
    use tokenfold_core::token_estimator::{ByteHeuristicEstimator, TokenEstimator};

    const RAW: &[u8] = br#"{ "items": [{"id":1},{"id":2}] }"#;
    #[derive(Default)]
    struct RefuseOriginal {
        checked: Cell<usize>,
        unbounded: Cell<usize>,
    }
    impl TokenEstimator for RefuseOriginal {
        fn info(&self) -> EstimatorInfo {
            ByteHeuristicEstimator.info()
        }
        fn count_bytes(&self, bytes: &[u8]) -> usize {
            if bytes == RAW {
                self.unbounded.set(self.unbounded.get() + 1);
            }
            ByteHeuristicEstimator.count_bytes(bytes)
        }
        fn count_bytes_until(&self, bytes: &[u8], _: &mut dyn FnMut() -> bool) -> Option<usize> {
            if bytes == RAW {
                self.checked.set(self.checked.get() + 1);
                return None;
            }
            Some(ByteHeuristicEstimator.count_bytes(bytes))
        }
    }
    let estimator = RefuseOriginal::default();
    let policy = CompressionPolicy::builder()
        .deadline_ms(5000)
        .encoding(tokenfold_core::OutputEncoding::Toon)
        .build()
        .unwrap();
    let result =
        tokenfold_core::compress_with_estimator(CompressionInput::json(RAW), &policy, &estimator);
    assert!(
        matches!(result, Err(tokenfold_core::TokenFoldError::InvalidInput(message)) if message.contains("TOON") && message.contains("deadline"))
    );
    assert_eq!(estimator.checked.get(), 1);
    assert_eq!(estimator.unbounded.get(), 0);
}

#[test]
fn timed_toon_uses_checked_final_accounting() {
    use tokenfold_core::report::EstimatorInfo;
    use tokenfold_core::token_estimator::{ByteHeuristicEstimator, TokenEstimator};

    struct RefuseEncodedCount;
    impl TokenEstimator for RefuseEncodedCount {
        fn info(&self) -> EstimatorInfo {
            ByteHeuristicEstimator.info()
        }
        fn count_bytes(&self, bytes: &[u8]) -> usize {
            ByteHeuristicEstimator.count_bytes(bytes)
        }
        fn count_bytes_until(&self, bytes: &[u8], _: &mut dyn FnMut() -> bool) -> Option<usize> {
            bytes.starts_with(b"{").then(|| self.count_bytes(bytes))
        }
    }
    let policy = CompressionPolicy::builder()
        .deadline_ms(5000)
        .encoding(tokenfold_core::OutputEncoding::Toon)
        .build()
        .unwrap();
    let result = tokenfold_core::pipeline::compress_with_estimator(
        CompressionInput::json(br#"{ "items": [{"id":1},{"id":2}] }"#),
        &policy,
        &RefuseEncodedCount,
    );
    assert!(
        matches!(result, Err(tokenfold_core::TokenFoldError::InvalidInput(message)) if message.contains("TOON") && message.contains("deadline"))
    );
}

#[test]
#[ignore = "manual C7 TOON wall-time evidence; run optimized on one thread"]
fn explicit_toon_deadline_probe() {
    use std::time::Instant;
    use tokenfold_core::{Fidelity, OutputEncoding, Representation, TokenFoldError};

    let policy = |ms| {
        let builder = CompressionPolicy::builder()
            .fidelity(Fidelity::Lossless)
            .representation(Representation::Json)
            .encoding(OutputEncoding::Toon);
        match ms {
            None => builder,
            Some(ms) => builder.deadline_ms(ms),
        }
        .build()
        .unwrap()
    };
    let untimed = policy(None);
    let timed = policy(Some(25));
    let encoder = tokenfold_core::pipeline::configured_estimator();
    for rows in [64, 1024, 8192] {
        let row = r#"{ "task_id": 423, "status": "queued", "active": true }"#;
        let body = format!("[{row}{}]", format!(",\n{row}").repeat(rows - 1));
        let input = &|| CompressionInput::json(body.as_bytes());
        let start = Instant::now();
        let reference =
            tokenfold_core::pipeline::compress_with_estimator(input(), &untimed, encoder).unwrap();
        let baseline = start.elapsed();
        for _ in 0..3 {
            let start = Instant::now();
            let result =
                tokenfold_core::pipeline::compress_with_estimator(input(), &timed, encoder);
            let elapsed = start.elapsed();
            let outcome = match result {
                Ok(report) => {
                    assert_eq!(report.bytes, reference.bytes);
                    assert_eq!(report.report.output_encoding, "toon");
                    assert!(report.report.encoding.unwrap().roundtrip_verified);
                    "verified"
                }
                Err(TokenFoldError::InvalidInput(message)) if message.contains("deadline") => {
                    "refused"
                }
                Err(error) => panic!("unexpected TOON failure: {error}"),
            };
            println!(
                "bytes={} untimed_us={} timed_us={} outcome={outcome}",
                body.len(),
                baseline.as_micros(),
                elapsed.as_micros()
            );
        }
    }
}

#[test]
fn toon_compression_legacy_policy_cannot_commit_pruning_before_encoding() {
    use tokenfold_core::budget::LossyPath;
    let result = CompressionPolicy::builder()
        .lossy(LossyPath::Heuristic)
        .encoding(tokenfold_core::OutputEncoding::Toon)
        .build();
    assert!(
        matches!(result, Err(tokenfold_core::TokenFoldError::ConfigError(message))
        if message.contains("pruning cannot be combined with TOON"))
    );
}

#[test]
fn toon_compression_legacy_refusal_never_creates_the_original_store() {
    let store = std::env::temp_dir().join(format!("tokenfold-toon-refused-{}", std::process::id()));
    let policy = CompressionPolicy::builder()
        .encoding(tokenfold_core::OutputEncoding::Toon)
        .store_originals(true)
        .retrieval_store_path(Some(store.clone()))
        .build()
        .unwrap();
    let result = tokenfold_core::compress(CompressionInput::json(b"[]"), &policy);
    assert!(
        matches!(result, Err(tokenfold_core::TokenFoldError::InvalidInput(message))
        if message.contains("byte size"))
    );
    assert!(!store.exists());
}

#[test]
fn candidate_that_finishes_late_keeps_the_last_verified_transform() {
    use std::time::{Duration, Instant};
    use tokenfold_core::report::{EstimatorInfo, TransformStatus};
    use tokenfold_core::token_estimator::{ByteHeuristicEstimator, TokenEstimator};

    struct SlowSecondCandidate {
        stop_at: Instant,
    }
    impl TokenEstimator for SlowSecondCandidate {
        fn info(&self) -> EstimatorInfo {
            ByteHeuristicEstimator.info()
        }
        fn count_bytes(&self, bytes: &[u8]) -> usize {
            if bytes.starts_with(br#"{"__tf_cols__":"#) {
                std::thread::sleep(self.stop_at.saturating_duration_since(Instant::now()));
            }
            bytes.len()
        }
    }
    let rows: Vec<_> = (0..40)
        .map(|id| serde_json::json!({"lengthy_id_field":id,"other_shared_field":"ready"}))
        .collect();
    let original = serde_json::to_vec_pretty(&rows).unwrap();
    let minified = serde_json::to_vec(&rows).unwrap();
    let policy = CompressionPolicy::builder()
        .deadline_ms(100)
        .build()
        .unwrap();
    let estimator = SlowSecondCandidate {
        stop_at: Instant::now() + Duration::from_millis(110),
    };
    let output = tokenfold_core::compress_with_estimator(
        CompressionInput::json(original),
        &policy,
        &estimator,
    )
    .unwrap();
    assert_eq!(output.bytes, minified);
    assert_eq!(output.report.bypass.unwrap().reason, "deadline");
    let statuses: Vec<_> = output
        .report
        .transforms
        .iter()
        .map(|step| (step.id.as_str(), step.status.clone()))
        .collect();
    assert!(statuses.contains(&("json_minify", TransformStatus::Applied)));
    assert!(statuses.contains(&("json_field_fold", TransformStatus::RolledBack)));
}

#[test]
fn invalid_json_fallback_counts_and_preserves_the_exact_bytes_it_returns() {
    let policy = CompressionPolicy::builder().build().unwrap();
    let raw = b"{\"incomplete\":\"\xff";
    let output = tokenfold_core::pipeline::compress_invalid_json(
        CompressionInput::command_output(raw),
        &policy,
        "wrap",
    )
    .unwrap();
    assert_eq!(output.bytes, raw);
    assert_eq!(output.report.status, Status::Passthrough);
    assert_eq!(
        output.report.compressed_tokens,
        output.report.original_tokens
    );
    assert_eq!(output.report.output_encoding, "native");
    assert_eq!(output.report.bypass.unwrap().reason, "invalid_json");
}

#[test]
fn generic_json_admission_preserves_strict_validation_and_workflow_bytes() {
    let policy = CompressionPolicy::builder()
        .representation(tokenfold_core::Representation::Json)
        .deadline_ms(0)
        .build()
        .unwrap();
    let excessive_depth = format!("{}0{}", "[".repeat(130), "]".repeat(130));
    for invalid in [
        br#"{"value":1e400}"#.as_slice(),
        br#"{"value":"\ud800"}"#.as_slice(),
        b"{\"key\":\"\xff\"}".as_slice(),
        br#"{"value":1}null"#.as_slice(),
        excessive_depth.as_bytes(),
    ] {
        assert!(matches!(
            tokenfold_core::compress(CompressionInput::json(invalid), &policy),
            Err(tokenfold_core::TokenFoldError::InvalidInput(_))
        ));
    }
    for valid in [
        br#"{ "n" : 1e+00, "n" : -0.0 }"#.as_slice(),
        br#"{ "tag" : "\u003cworkflow> keep  literal whitespace </workflow>" }"#.as_slice(),
        br#""\u003csystem-reminder> keep  literal whitespace </system-reminder>""#.as_slice(),
    ] {
        let output = tokenfold_core::compress(CompressionInput::json(valid), &policy).unwrap();
        assert_eq!(output.bytes, valid);
    }
    let tagged = br#"{ "tag" : "\u003cworkflow> keep  literal whitespace </workflow>" }"#;
    let untimed = CompressionPolicy::builder()
        .representation(tokenfold_core::Representation::Json)
        .build()
        .unwrap();
    let output = tokenfold_core::compress(CompressionInput::json(tagged), &untimed).unwrap();
    assert_eq!(output.bytes, tagged);
    assert_eq!(output.report.bypass.unwrap().reason, "workflow_tag");
}

#[cfg(feature = "tiktoken")]
#[test]
fn generic_json_admission_keeps_provider_estimates_even_with_escaped_hints() {
    let policy = CompressionPolicy::builder()
        .representation(tokenfold_core::Representation::Json)
        .target_tokens(100)
        .require_target(true)
        .build()
        .unwrap();
    for (raw, exact) in [
        (br#"{"model":"gpt-4o","input":"hello"}"#.as_slice(), true),
        (
            br#"{"model":"Claude-sonnet-test","info":"not an envelope"}"#.as_slice(),
            true,
        ),
        (
            br#"{"model":"bedrock.Anthropic.CLAUDE-sonnet-test","input":"hello"}"#.as_slice(),
            false,
        ),
        (
            br#"{"model":"\u0067emini-test","in\u0070ut":"hello"}"#.as_slice(),
            false,
        ),
        (
            br#"{"conte\u006ets":[{"parts":[{"text":"hello"}]}]}"#.as_slice(),
            false,
        ),
        (
            br#"{"contents":[{"parts":[{"text":"hello"}]}]}"#.as_slice(),
            false,
        ),
    ] {
        let output = tokenfold_core::compress(CompressionInput::json(raw), &policy).unwrap();
        assert_eq!(output.report.estimator.is_exact, exact, "{raw:?}");
        assert_eq!(output.report.meets_exact_target(), exact, "{raw:?}");
    }
}

#[test]
fn core_auto_matches_the_detected_pipeline() {
    use tokenfold_core::compress_with_estimator;
    use tokenfold_core::token_estimator::ByteHeuristicEstimator;

    let policy = CompressionPolicy::builder().build().unwrap();
    let cases: &[(&[u8], InputFormat)] = &[
        (br#"{ "items": [1, 2] }"#, InputFormat::Json),
        (br#"{ "messages": [] }"#, InputFormat::Json),
        (
            br#"{ "messages": [{ "role": "user", "content": "Keep the return date." }] }"#,
            InputFormat::OpenAiJson,
        ),
        (
            br#"{ "system": "Do not guess.", "messages": [{"role":"user","content":"Check the date."}] }"#,
            InputFormat::AnthropicJson,
        ),
        (b"--- a/file\n+++ b/file\n@@ -1 +1 @@\n-old\n+new\n", InputFormat::GitDiff),
        (b"Meeting notes\nThe release is after the audit.\n", InputFormat::PlainText),
    ];
    for (bytes, format) in cases {
        let input = CompressionInput {
            format: InputFormat::Auto,
            bytes: bytes.to_vec(),
        };
        let expected = CompressionInput {
            format: *format,
            bytes: bytes.to_vec(),
        };
        assert_eq!(
            compress_with_estimator(input.clone(), &policy, &ByteHeuristicEstimator).unwrap(),
            compress_with_estimator(expected.clone(), &policy, &ByteHeuristicEstimator).unwrap(),
            "{format:?}"
        );
        assert_eq!(
            tokenfold_core::budget::protected_floor(&input, &policy, &ByteHeuristicEstimator),
            tokenfold_core::budget::protected_floor(&expected, &policy, &ByteHeuristicEstimator),
            "{format:?}"
        );
    }
}

#[test]
fn wrapped_auto_uses_command_output_fallback_without_overriding_explicit_format() {
    let policy = CompressionPolicy::builder().build().unwrap();
    for (format, bytes, expected) in [
        (
            InputFormat::Auto,
            b"\x1b[31mcommand failed\x1b[0m".as_slice(),
            "command_output",
        ),
        (InputFormat::Auto, br#"{"exit":1}"#.as_slice(), "json"),
        (
            InputFormat::PlainText,
            br#"{"exit":1}"#.as_slice(),
            "plain_text",
        ),
    ] {
        let input = CompressionInput {
            format,
            bytes: bytes.to_vec(),
        };
        let output =
            tokenfold_core::pipeline::compress_wrapped(input, &policy, std::time::Instant::now())
                .unwrap();
        assert_eq!(output.report.format, expected);
    }
}

#[test]
fn provider_pipeline_applies_only_reversible_json_minification() {
    let payload = serde_json::json!({
        "messages": [{"role": "user", "content": "hi"}],
        "tools": [{
            "type": "function",
            "function": {
                "name": "lookup",
                "description": "Looks something up.",
                "parameters": {"type": "object", "properties": {"q": {"type": "string"}}},
                "examples": ["a", "b", "c", "d", "e"]
            }
        }]
    });
    let bytes = format!("{payload:#}").into_bytes(); // pretty-printed, so json_minify has work to do
    let input = CompressionInput::openai_json(bytes);
    let policy = CompressionPolicy::builder().build().unwrap();

    let output = tokenfold_core::compress(input, &policy).unwrap();

    let ids: Vec<&str> = output
        .report
        .transforms
        .iter()
        .map(|t| t.id.as_str())
        .collect();
    assert!(ids.contains(&"json_minify"));
    assert!(!ids.contains(&"schema_compaction"));

    let value: serde_json::Value = serde_json::from_slice(&output.bytes).unwrap();
    let examples = value["tools"][0]["function"]["examples"]
        .as_array()
        .unwrap();
    assert_eq!(examples.len(), 5, "presets must preserve every example");
}

#[test]
fn conservative_mode_preserves_tool_description_byte_for_byte() {
    let description = "Looks up account balance by customer ID — never guess the balance.";
    let payload = serde_json::json!({
        "messages": [{"role": "user", "content": "hi"}],
        "tools": [{
            "type": "function",
            "function": {
                "name": "lookup_balance",
                "description": description,
                "parameters": {"type": "object"},
                "examples": ["a", "b", "c"]
            }
        }]
    });
    let input = CompressionInput::openai_json(serde_json::to_vec(&payload).unwrap());
    let policy = CompressionPolicy::builder()
        .preset(Preset::Conservative)
        .build()
        .unwrap();

    let output = tokenfold_core::compress(input, &policy).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&output.bytes).unwrap();
    assert_eq!(
        value["tools"][0]["function"]["description"].as_str(),
        Some(description)
    );
}

#[test]
fn protected_content_survives_a_multiturn_conversation() {
    let early_fact = "the account ID is ACC-88213";
    let payload = serde_json::json!({
        "messages": [
            {"role": "system", "content": "You are a helpful assistant."},
            {"role": "user", "content": early_fact},
            {"role": "assistant", "content": "Got it, noted."},
            {"role": "user", "content": "What was the account ID again?"},
        ]
    });
    let input = CompressionInput::openai_json(serde_json::to_vec(&payload).unwrap());
    let policy = CompressionPolicy::builder().build().unwrap();

    let output = tokenfold_core::compress(input, &policy).unwrap();
    let text = String::from_utf8_lossy(&output.bytes);
    assert!(
        text.contains("You are a helpful assistant."),
        "system turn must survive"
    );
    assert!(
        text.contains("What was the account ID again?"),
        "latest user turn must survive"
    );
}

#[test]
fn unreachable_target_below_floor_keeps_protected_content_and_reports_status() {
    let payload = serde_json::json!({
        "messages": [
            {"role": "system", "content": "You must always answer in French."},
            {"role": "user", "content": "bonjour"},
        ]
    });
    let input = CompressionInput::openai_json(serde_json::to_vec(&payload).unwrap());
    let policy = CompressionPolicy::builder()
        .target_tokens(1)
        .build()
        .unwrap();

    let output = tokenfold_core::compress(input, &policy).unwrap();
    assert!(matches!(
        output.report.status,
        Status::Compressed | Status::Passthrough
    ));
    let text = String::from_utf8_lossy(&output.bytes);
    assert!(text.contains("You must always answer in French."));
    let budget = output.report.budget.expect("budget populated");
    assert!(budget.achieved_tokens >= budget.protected_floor);
}

#[test]
fn schema_compaction_is_not_selected_by_any_preset() {
    // The system message's content is a *structured* JSON value (not a plain string) that
    // itself contains an "examples" array. schema_compaction shortens every "examples" array
    // in the document, including this one — which would corrupt protected system content.
    // The pipeline must roll that specific application back rather than ship a corrupted
    // protected segment.
    let payload = serde_json::json!({
        "messages": [
            {
                "role": "system",
                "content": {"policy": "always cite sources", "examples": [1, 2, 3, 4, 5]}
            },
            {"role": "user", "content": "question"},
        ]
    });
    let input = CompressionInput::openai_json(serde_json::to_vec(&payload).unwrap());
    let policy = CompressionPolicy::builder().build().unwrap();

    let output = tokenfold_core::compress(input, &policy).unwrap();

    assert!(
        output
            .report
            .transforms
            .iter()
            .all(|t| t.id != "schema_compaction")
    );

    // The protected system content's full original "examples" array must survive untouched.
    let value: serde_json::Value = serde_json::from_slice(&output.bytes).unwrap();
    let system_examples = value["messages"][0]["content"]["examples"]
        .as_array()
        .unwrap();
    assert_eq!(system_examples.len(), 5);
}

#[test]
fn redaction_runs_before_any_report_field_is_populated() {
    let secret = "sk-abcdEFGH1234567890123456";
    let input = CompressionInput::plain_text(format!("api key: {secret}").into_bytes());
    let policy = CompressionPolicy::builder().build().unwrap();

    let output = tokenfold_core::compress(input, &policy).unwrap();

    assert!(!contains(&output.bytes, secret.as_bytes()));
    for warning in &output.report.warnings {
        assert!(!warning.message.contains(secret));
    }
    let debug_repr = format!("{:?}", output.report);
    assert!(!debug_repr.contains(secret));
}

#[test]
fn git_status_bypasses_compressors_even_below_the_protected_floor() {
    use std::fmt::Write;
    use tokenfold_core::report::BudgetStatus;
    use tokenfold_core::token_estimator::ByteHeuristicEstimator;

    let mut status = "## main...origin/main\r\n".to_string();
    for index in 0..300 {
        write!(status, " M src/file_{index}.rs\r\n").unwrap();
    }
    let policy = CompressionPolicy::builder()
        .preset(Preset::Aggressive)
        .target_tokens(1)
        .build()
        .unwrap();
    let input = CompressionInput::command_output(status.as_bytes());
    let preflight_floor =
        tokenfold_core::budget::protected_floor(&input, &policy, &ByteHeuristicEstimator);
    let output =
        tokenfold_core::compress_with_estimator(input, &policy, &ByteHeuristicEstimator).unwrap();

    assert!(
        output.bytes == status.as_bytes(),
        "changed a git status listing"
    );
    assert_eq!(output.report.status, Status::Passthrough);
    assert_eq!(output.report.transforms.len(), 1);
    assert_eq!(output.report.transforms[0].id, "secret_redaction");
    let budget = output.report.budget.unwrap();
    assert_eq!(budget.status, BudgetStatus::BestEffort);
    assert!(budget.achieved_tokens > budget.target_tokens.unwrap());
    assert_eq!(budget.protected_floor, budget.achieved_tokens);
    assert_eq!(budget.protected_floor, preflight_floor);
}

#[test]
fn git_status_still_runs_mandatory_redaction() {
    let original = b"## main...origin/main\n?? sk-abcdEFGH1234567890123456.txt\n";
    let expected = tokenfold_core::transforms::redaction::redact(original).bytes;
    assert_ne!(expected, original);
    let output = tokenfold_core::compress(
        CompressionInput::plain_text(original),
        &CompressionPolicy::builder().build().unwrap(),
    )
    .unwrap();

    assert_eq!(output.bytes, expected);
    assert_eq!(output.report.status, Status::Compressed);
    assert_eq!(output.report.transforms.len(), 1);
    assert_eq!(output.report.transforms[0].id, "secret_redaction");
}

#[test]
fn raw_provider_envelope_with_audio_stays_inline_and_is_not_counted_exactly() {
    let wire = br#"{ "model":"gpt-4o", "messages":[{"role":"user","content":[{ "type":"input_audio", "input_audio":{"data":"QQ\u003d\u003d","format":"wav"} }]}] }"#;
    let policy = CompressionPolicy::builder()
        .fidelity(tokenfold_core::Fidelity::Lossless)
        .build()
        .unwrap();
    let output = tokenfold_core::compress(
        CompressionInput {
            bytes: wire.to_vec(),
            format: tokenfold_core::InputFormat::OpenAiJson,
        },
        &policy,
    )
    .unwrap();
    assert_eq!(output.bytes, wire);
    assert!(!output.report.estimator.is_exact);
    let [audio] = output.report.passthrough.as_slice() else {
        panic!("expected one audio part");
    };
    assert_eq!(audio.path, "/messages/0/content/0");
    assert_eq!(
        audio.token_count,
        tokenfold_core::fit::TokenCount::unavailable()
    );
}

#[test]
fn mode_matrix_fixture_mirrors_the_rust_source_of_truth() {
    use tokenfold_core::InputFormat;
    use tokenfold_core::modes::ALL_ENTRIES;

    #[derive(serde::Deserialize)]
    struct MatrixFile {
        transforms: Vec<MatrixEntry>,
    }

    #[derive(serde::Deserialize)]
    struct MatrixEntry {
        id: String,
        version: String,
        conservative_enabled: bool,
        balanced_enabled: bool,
        aggressive_enabled: bool,
        experimental: bool,
        max_ratio_conservative: f64,
        max_ratio_balanced: f64,
        max_ratio_aggressive: f64,
        applicable_formats: Vec<String>,
    }

    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tests/fixtures/mode_matrix.toml");
    let raw = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!("failed to read {}: {e}", path.display());
    });
    let matrix: MatrixFile = toml::from_str(&raw).expect("valid mode_matrix.toml");

    assert_eq!(matrix.transforms.len(), ALL_ENTRIES.len());
    for fixture in &matrix.transforms {
        let entry = ALL_ENTRIES
            .iter()
            .find(|e| e.transform_id.as_str() == fixture.id)
            .unwrap_or_else(|| panic!("modes.rs has no entry for fixture id {}", fixture.id));
        assert_eq!(entry.version, fixture.version, "{}: version", fixture.id);
        assert_eq!(
            entry.conservative_enabled, fixture.conservative_enabled,
            "{}: conservative_enabled",
            fixture.id
        );
        assert_eq!(
            entry.balanced_enabled, fixture.balanced_enabled,
            "{}: balanced_enabled",
            fixture.id
        );
        assert_eq!(
            entry.aggressive_enabled, fixture.aggressive_enabled,
            "{}: aggressive_enabled",
            fixture.id
        );
        assert_eq!(
            entry.experimental, fixture.experimental,
            "{}: experimental",
            fixture.id
        );
        assert_eq!(
            entry.max_ratio_conservative, fixture.max_ratio_conservative,
            "{}: max_ratio_conservative",
            fixture.id
        );
        assert_eq!(
            entry.max_ratio_balanced, fixture.max_ratio_balanced,
            "{}: max_ratio_balanced",
            fixture.id
        );
        assert_eq!(
            entry.max_ratio_aggressive, fixture.max_ratio_aggressive,
            "{}: max_ratio_aggressive",
            fixture.id
        );

        let format_from_str = |s: &str| match s {
            "openai_json" => InputFormat::OpenAiJson,
            "anthropic_json" => InputFormat::AnthropicJson,
            "json" => InputFormat::Json,
            "plain_text" => InputFormat::PlainText,
            "command_output" => InputFormat::CommandOutput,
            "git_diff" => InputFormat::GitDiff,
            other => panic!("unknown format {other} in fixture"),
        };
        for format_str in &fixture.applicable_formats {
            let format = format_from_str(format_str);
            assert!(
                entry.applicable_formats.contains(&format),
                "{}: modes.rs is missing applicable_format {format_str}",
                fixture.id
            );
        }
        assert_eq!(
            entry.applicable_formats.len(),
            fixture.applicable_formats.len(),
            "{}: applicable_formats length mismatch",
            fixture.id
        );
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}
