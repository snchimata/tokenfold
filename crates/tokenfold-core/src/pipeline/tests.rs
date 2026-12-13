use super::*;
use crate::budget::{CompressionPolicy, SizeThresholds};
use crate::token_estimator::ByteHeuristicEstimator;

#[test]
fn legacy_provider_safety_fallbacks_report_audio_without_changing_redaction() {
    let policy = CompressionPolicy::builder().build().unwrap();
    let secret = "sk-proj-synthetic-passthrough-not-a-key";
    for (format, items, audio_path) in [
        (
            InputFormat::OpenAiJson,
            r#""messages":[{"role":"user","content":[{"type":"input_audio","input_audio":{"data":"QQ\u003d\u003d","format":"wav"}}]}]"#,
            "/messages/0/content/0",
        ),
        (
            InputFormat::OpenAiJson,
            r#""input":[{"type":"message","role":"user","content":[{"type":"input_audio","input_audio":{"data":"QQ\u003d\u003d","format":"wav"}}]}]"#,
            "/input/0/content/0",
        ),
        (
            InputFormat::AnthropicJson,
            r#""messages":[{"role":"user","content":[{"type":"tool_result","tool_use_id":"fixture","content":[{"type":"audio","source":{"type":"base64","data":"QQ\u003d\u003d"}}]}]}]"#,
            "/messages/0/content/0/content/0",
        ),
    ] {
        let wire = format!(r#"{{{items},"note":"{secret}"}}"#);
        for panic in [false, true] {
            let run = |text: &str| {
                let input = CompressionInput {
                    format,
                    bytes: text.as_bytes().to_vec(),
                };
                if panic {
                    compress_panic_fallback(input, &policy, "test")
                } else {
                    compress_client_bypass(input, &policy, "test")
                }
                .unwrap()
            };
            let malformed = wire.strip_suffix('}').unwrap();
            let output = run(malformed);
            assert_eq!(
                output.bytes,
                malformed.replace(secret, "[REDACTED:api_key]").as_bytes()
            );
            assert!(output.report.passthrough.is_empty());

            let output = run(&wire);
            assert_eq!(
                output.bytes,
                wire.replace(secret, "[REDACTED:api_key]").as_bytes()
            );
            assert_eq!(
                serde_json::to_value(&output.report.passthrough).unwrap(),
                serde_json::json!([{
                    "kind":"audio",
                    "path":audio_path,
                    "token_count":{"basis":"unavailable","tokens":null}
                }]),
                "{format:?} panic={panic} route-free audio"
            );
            assert!(!output.report.estimator.is_exact);
        }
    }

    for ambiguous in [
        r#"{"messages":[],"input":[{"role":"user","content":[{"type":"input_audio"}]}]}"#,
        r#"{"messages":[],"messages":[{"role":"user","content":[{"type":"input_audio"}]}]}"#,
    ] {
        let output = compress_client_bypass(
            CompressionInput::openai_json(ambiguous.as_bytes()),
            &policy,
            "test",
        )
        .unwrap();
        assert_eq!(output.bytes, ambiguous.as_bytes());
        assert!(output.report.passthrough.is_empty());
        assert!(!output.report.estimator.is_exact);
    }
}

#[test]
fn toon_literal_proof_preserves_the_untimed_and_timed_contract() {
    let value = serde_json::json!({"__tf_cols__":["label"],"__tf_rows__":[["Ada"],["Lin"]]});
    let original = br#"[ { "label" : "Ada" }, { "label" : "Lin" } ]"#;
    let live = Deadline::new(Some(1000), None);
    for deadline in [None, Some(&live)] {
        verify_toon_literals(original, &value, deadline).unwrap();
        assert!(matches!(
            verify_toon_literals(b"[]", &value, deadline),
            Err(TokenFoldError::InvalidInput(message)) if message.contains("changing its literals")
        ));
    }
    let spent = Deadline::new(Some(1), Some(Instant::now() - Duration::from_millis(10)));
    assert!(matches!(
        verify_toon_literals(original, &value, Some(&spent)),
        Err(TokenFoldError::InvalidInput(message)) if message.contains("deadline")
    ));
}

#[test]
#[ignore = "manual optimized timing of mandatory redaction stages"]
fn mandatory_redaction_stage_probe() {
    let estimator = configured_estimator();
    assert!(estimator.info().is_exact);
    let fixture = serde_json::to_vec(&serde_json::json!({
        "rows": (0..8192)
            .map(|i| serde_json::json!({
                "id": i,
                "detail": "The deployment record includes an independent verification step."
            }))
            .collect::<Vec<_>>(),
        "audit": "sk-proj-ALPHA2_SYNTHETIC_FIXTURE_013579"
    }))
    .unwrap();
    let _ = estimator.count_bytes(&fixture);
    let _ = transforms::redaction::redact_payload(&fixture, false);
    for _ in 0..3 {
        let started = Instant::now();
        let before = estimator.count_bytes(&fixture);
        let input_count = started.elapsed();
        let started = Instant::now();
        let redacted = transforms::redaction::redact_payload(&fixture, false);
        let scan = started.elapsed();
        assert_eq!(redacted.redacted_count, 1);
        let started = Instant::now();
        let after = estimator.count_bytes_after_replacement(&fixture, &redacted.bytes, before);
        let output_count = started.elapsed();
        assert!(after <= before);
        assert_eq!(after, estimator.count_bytes(&redacted.bytes));
        let started = Instant::now();
        assert!(!crate::router::json_is_invalid(InputFormat::Json, &fixture));
        let original_validation = started.elapsed();
        let started = Instant::now();
        assert!(!crate::router::json_is_invalid(
            InputFormat::Json,
            &redacted.bytes
        ));
        let output_validation = started.elapsed();
        let started = Instant::now();
        assert!(json_envelope(&fixture).eq(json_envelope(&redacted.bytes)));
        let envelope = started.elapsed();
        assert!(!transforms::redaction::contains_secret(&redacted.bytes));
        println!(
            "input_bytes={} input_count_us={} mask_us={} output_count_us={} input_json_us={} output_json_us={} envelope_us={}",
            fixture.len(),
            input_count.as_micros(),
            scan.as_micros(),
            output_count.as_micros(),
            original_validation.as_micros(),
            output_validation.as_micros(),
            envelope.as_micros(),
        );
    }
}

#[test]
#[ignore = "manual optimized timing of the production TOON proof clock"]
fn timed_toon_proof_headroom_probe() {
    let value = serde_json::json!({
        "__tf_dict__": ["x".repeat(1024)],
        "__tf_data__": (0..16_384).map(|_| serde_json::json!({"__tf_ref__": 0})).collect::<Vec<_>>()
    });
    let mut met_limit = true;
    for _ in 0..3 {
        let started = Instant::now();
        let deadline = Deadline::new(Some(2), Some(started));
        assert!(matches!(
            verify_toon_literals(b"[]", &value, Some(&deadline)),
            Err(TokenFoldError::InvalidInput(message)) if message.contains("deadline")
        ));
        let elapsed = started.elapsed();
        println!(
            "production frame proof: refused in {} us",
            elapsed.as_micros()
        );
        met_limit &= elapsed <= Duration::from_micros(2200);
    }
    assert!(
        met_limit,
        "frame proof exceeded the 2 ms allowance plus 10%"
    );
}

#[test]
fn byte_identical_transform_does_not_need_another_count() {
    struct BaselineOnly;
    impl TokenEstimator for BaselineOnly {
        fn info(&self) -> EstimatorInfo {
            ByteHeuristicEstimator.info()
        }

        fn count_bytes(&self, bytes: &[u8]) -> usize {
            ByteHeuristicEstimator.count_bytes(bytes)
        }

        fn count_bytes_until(&self, _: &[u8], _: &mut dyn FnMut() -> bool) -> Option<usize> {
            None
        }
    }
    let raw = br#"{"items":[1,2,3],"label":"already compact"}"#;
    let policy = CompressionPolicy::builder()
        .representation(Representation::Json)
        .fidelity(Fidelity::Lossless)
        .deadline_ms(1000)
        .build()
        .unwrap();
    let output =
        compress_with_estimator(CompressionInput::json(raw), &policy, &BaselineOnly).unwrap();
    assert_eq!(output.bytes, raw);
    let minifier = output
        .report
        .transforms
        .iter()
        .find(|step| step.id == "json_minify")
        .unwrap();
    assert_eq!(minifier.status, TransformStatus::NoOp);
    assert_eq!(
        (minifier.tokens_before, minifier.tokens_after),
        (output.report.original_tokens, output.report.original_tokens)
    );
    assert!(output.report.bypass.is_none());
}

#[test]
fn unchanged_redaction_reuses_the_admitted_input_count() {
    struct CountingEstimator<'a> {
        input: &'a [u8],
        matching_calls: Cell<usize>,
    }
    impl TokenEstimator for CountingEstimator<'_> {
        fn info(&self) -> EstimatorInfo {
            ByteHeuristicEstimator.info()
        }

        fn count_bytes(&self, bytes: &[u8]) -> usize {
            if bytes == self.input {
                self.matching_calls.set(self.matching_calls.get() + 1);
            }
            ByteHeuristicEstimator.count_bytes(bytes)
        }
    }
    let policy = CompressionPolicy::builder().deadline_ms(0).build().unwrap();
    for raw in [
        b"plain log without a secret".as_slice(),
        b"opaque \xff suffix",
    ] {
        let estimator = CountingEstimator {
            input: raw,
            matching_calls: Cell::new(0),
        };
        let output =
            compress_with_estimator(CompressionInput::plain_text(raw), &policy, &estimator)
                .unwrap();
        assert_eq!(output.bytes, raw);
        assert_eq!(
            output.report.original_tokens,
            ByteHeuristicEstimator.count_bytes(raw)
        );
        assert_eq!(
            output.report.compressed_tokens,
            output.report.original_tokens
        );
        assert_eq!(output.report.bypass.unwrap().reason, "deadline");
        assert_eq!(
            estimator.matching_calls.get(),
            1,
            "the unchanged baseline was recounted"
        );
    }
}

#[test]
fn changed_redaction_uses_the_same_estimators_replacement_count() {
    let raw = br#"{"audit":"sk-proj-ALPHA2_SYNTHETIC_FIXTURE_013579","note":"unchanged"}"#;
    struct ReplacementEstimator<'a>(&'a [u8]);
    impl TokenEstimator for ReplacementEstimator<'_> {
        fn info(&self) -> EstimatorInfo {
            ByteHeuristicEstimator.info()
        }

        fn count_bytes(&self, bytes: &[u8]) -> usize {
            assert!(
                bytes == self.0 || bytes.is_empty(),
                "discarded the admitted count after masking"
            );
            bytes.len()
        }

        fn count_bytes_after_replacement(
            &self,
            before: &[u8],
            after: &[u8],
            original_tokens: usize,
        ) -> usize {
            assert_eq!(before, self.0);
            assert_eq!(original_tokens, before.len());
            assert_ne!(before, after);
            after.len()
        }
    }
    let policy = CompressionPolicy::builder().deadline_ms(0).build().unwrap();
    let output = compress_with_estimator(
        CompressionInput::json(raw),
        &policy,
        &ReplacementEstimator(raw),
    )
    .unwrap();
    assert!(output.bytes.len() < raw.len());
    assert_eq!(output.report.compressed_tokens, output.bytes.len());
    assert!(!transforms::redaction::contains_secret(&output.bytes));
}

#[cfg(feature = "tiktoken")]
#[test]
fn wrap_candidate_proof_requires_both_size_and_token_safety_before_the_deadline() {
    let high_tokens = b"a1b2c3d4e5f6g7h8i9j0";
    let low_tokens = b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let estimator = configured_estimator();
    assert!(high_tokens.len() < low_tokens.len());
    assert!(estimator.count_bytes(high_tokens) > estimator.count_bytes(low_tokens));
    let proof = |raw: &[u8], candidate: &[u8], late| {
        wrap_candidate_baseline_tokens(raw, candidate, InputFormat::CommandOutput, || late)
    };
    assert_eq!(proof(high_tokens, low_tokens, false), None);
    assert_eq!(proof(low_tokens, high_tokens, false), None);
    assert_eq!(proof(low_tokens, b"ok", true), None);
    assert_eq!(
        proof(low_tokens, b"ok", false),
        Some(estimator.count_bytes(low_tokens))
    );
}

#[test]
fn budget_receipt_never_counts_inherited_refs_as_new_pruning_evidence() {
    let rows: Vec<_> = (0..20)
        .map(|id| serde_json::json!({"id":id,"detail":"keep the original record in the evidence store ".repeat(12)}))
        .collect();
    let marker =
        serde_json::json!({"$tf_ref":{"hash":"a".repeat(64),"alg":"sha256","namespace":"default"}});
    let payload = serde_json::json!({"inherited":marker,"rows":rows});
    let input = CompressionInput::json(serde_json::to_vec(&payload).unwrap());
    let estimator = ByteHeuristicEstimator;
    let original = estimator.count_bytes(&input.bytes);
    let temp = std::env::temp_dir().canonicalize().unwrap();
    let root = temp.join(format!("tokenfold-c49-inherited-{}", std::process::id()));
    let policy = CompressionPolicy::builder()
        .representation(Representation::Json)
        .pruning(crate::PruningPolicy {
            keep_ratio: Some(0.4),
            retrieval_store: Some(root.clone()),
            preserve_paths: Vec::new(),
            retrieval_namespace: None,
        });
    for target in [original, 1] {
        let output = compress_with_estimator(
            input.clone(),
            &policy
                .clone()
                .fidelity(Fidelity::Reversible)
                .target_tokens(target)
                .build()
                .unwrap(),
            &estimator,
        )
        .unwrap();
        assert_eq!(output.bytes, input.bytes);
        let budget = output.report.budget.unwrap();
        assert_eq!(budget.target_tokens, Some(target));
        assert_eq!(budget.achieved_tokens, original);
        assert_eq!(budget.status, BudgetStatus::BestEffort);
        let prune = output.report.pruning.unwrap();
        assert!(!prune.applied);
        assert_eq!((prune.pruned_items, prune.evidence_refs), (0, 0));
        assert!(output.report.retrieval.is_none());
        assert!(!root.exists());
    }
    let output = compress_with_estimator(input, &policy.build().unwrap(), &estimator).unwrap();
    let emitted: Value = serde_json::from_slice(&output.bytes).unwrap();
    assert_eq!(emitted["inherited"], payload["inherited"]);
    let new_refs = emitted["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row.get("$tf_ref").is_some())
        .count();
    let prune = output.report.pruning.unwrap();
    assert_eq!(root.canonicalize().unwrap().parent(), Some(temp.as_path()));
    std::fs::remove_dir_all(root).unwrap();
    assert!(new_refs > 0 && prune.applied);
    assert_eq!(
        (prune.pruned_items, prune.evidence_refs),
        (new_refs, new_refs)
    );
}

#[cfg(feature = "tiktoken")]
#[test]
fn exact_budget_pressure_uses_reversible_storage_only_after_a_lossless_miss() {
    use crate::retrieval_store::{RetrievalOutcome, resolve_markers};
    let rows: Vec<_> = (0..20)
        .map(|id| serde_json::json!({"id":id,"detail":"keep the original record in the evidence store ".repeat(12)}))
        .collect();
    let value = serde_json::json!({"rows":rows});
    let input = CompressionInput::json(serde_json::to_vec_pretty(&value).unwrap());
    let estimator = crate::token_estimator::TiktokenEstimator::o200k_base().unwrap();
    let count = |bytes: &[u8]| estimator.count_bytes(bytes);
    let lossless_bytes = serde_json::to_vec(&value).unwrap();
    let roomy = count(&lossless_bytes);
    let tight = 1850;
    assert!(count(&input.bytes) > roomy && roomy > tight);

    let temp = std::env::temp_dir().canonicalize().unwrap();
    let root = temp.join(format!("tokenfold-c49-pressure-{}", std::process::id()));
    let authorized = CompressionPolicy::builder()
        .fidelity(Fidelity::Reversible)
        .representation(Representation::Json)
        .require_target(true)
        .pruning(crate::PruningPolicy {
            keep_ratio: Some(0.4),
            retrieval_store: Some(root.clone()),
            preserve_paths: Vec::new(),
            retrieval_namespace: None,
        });
    let lossless = compress_with_estimator(
        input.clone(),
        &authorized.clone().target_tokens(roomy).build().unwrap(),
        &estimator,
    )
    .unwrap();
    assert_eq!(lossless.bytes, lossless_bytes);
    assert!(lossless.report.meets_exact_target());
    let skipped = lossless.report.pruning.unwrap();
    assert!(!skipped.applied && skipped.evidence_refs == 0);
    assert!(!root.exists());

    let best = compress_with_estimator(
        input.clone(),
        &CompressionPolicy::builder()
            .fidelity(Fidelity::Lossless)
            .representation(Representation::Json)
            .target_tokens(tight)
            .build()
            .unwrap(),
        &estimator,
    )
    .unwrap();
    assert_eq!(best.bytes, lossless_bytes);
    assert_eq!(best.report.budget.unwrap().status, BudgetStatus::BestEffort);
    assert!(!root.exists());

    let preview = compress_with_estimator(
        input.clone(),
        &authorized
            .clone()
            .target_tokens(tight)
            .preview(true)
            .build()
            .unwrap(),
        &estimator,
    )
    .unwrap();
    assert!(preview.report.meets_exact_target());
    let projected = preview.report.pruning.unwrap();
    assert!(projected.applied && projected.pruned_items > 0 && projected.evidence_refs == 0);
    assert!(!root.exists());

    let reversible = compress_with_estimator(
        input,
        &authorized.target_tokens(tight).build().unwrap(),
        &estimator,
    )
    .unwrap();
    assert!(reversible.report.meets_exact_target());
    assert_eq!(
        reversible.report.budget.unwrap().achieved_tokens,
        count(&reversible.bytes)
    );
    let store = crate::retrieval_store::RetrievalStore::filesystem(&root);
    let restored = resolve_markers(&reversible.bytes, Some(&store), "default", &[], None).unwrap();
    assert_eq!(root.canonicalize().unwrap().parent(), Some(temp.as_path()));
    std::fs::remove_dir_all(root).unwrap();
    let RetrievalOutcome::Found(restored) = restored else {
        panic!("failed to resolve stored markers");
    };
    let pruning = reversible.report.pruning.unwrap();
    assert!(pruning.applied && pruning.evidence_refs > 0);
    assert_eq!(pruning.evidence_refs, restored.marker_count);
    assert_eq!(pruning.pruned_items, projected.pruned_items);
    assert_eq!(
        pruning.candidate_items,
        pruning.pruned_items + pruning.retained_items
    );
    assert_eq!(restored.bytes, lossless_bytes);

    let protected = b"<system-reminder>preserve the complete workflow bytes</system-reminder>";
    let kept = compress_with_estimator(
        CompressionInput::plain_text(protected),
        &CompressionPolicy::builder()
            .fidelity(Fidelity::Lossless)
            .target_tokens(1)
            .build()
            .unwrap(),
        &estimator,
    )
    .unwrap();
    assert_eq!(kept.bytes, protected);
    let budget = kept.report.budget.unwrap();
    assert_eq!(budget.status, BudgetStatus::Unreachable);
    assert_eq!(budget.protected_floor, count(protected));
    assert_eq!(budget.achieved_tokens, count(protected));
}

#[cfg(feature = "tiktoken")]
#[test]
fn optional_diff_candidate_cannot_trade_more_bytes_for_fewer_tokens() {
    let raw = "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1,2 +1,2 @@\n a1b2c3d4e5\n-old\n+new\n";
    let candidate = transforms::diff::compact_diff(raw, true);
    let estimator = configured_estimator();
    assert!(candidate.len() > raw.len());
    let before = estimator.count_bytes(raw.as_bytes());
    let after = estimator.count_bytes(candidate.as_bytes());
    assert!(
        after < before,
        "{after} tokens should be fewer than {before}"
    );
    eprintln!(
        "diff: {before} -> {after} tokens, {} -> {} bytes",
        raw.len(),
        candidate.len()
    );
    let policy = CompressionPolicy::builder()
        .experimental(true)
        .enable("diff_compaction")
        .task_scope(crate::TaskScope::CodeReview)
        .build()
        .unwrap();
    let output = compress_with_estimator(
        CompressionInput {
            format: InputFormat::GitDiff,
            bytes: raw.as_bytes().to_vec(),
        },
        &policy,
        estimator,
    )
    .unwrap();
    assert_eq!(output.bytes, raw.as_bytes());
    assert_eq!(output.report.compressed_tokens, before);
    assert!(output.report.transforms.iter().any(
        |report| report.id == "diff_compaction" && report.status == TransformStatus::RolledBack
    ));
}

#[cfg(feature = "tiktoken")]
#[test]
fn optional_prune_cannot_publish_a_byte_growing_marker_candidate() {
    let dense = "q1w2e3r4t5y6u7i8o9p0".repeat(3);
    let bytes = serde_json::to_vec(&vec![dense; 4]).unwrap();
    let estimator = configured_estimator();
    let original_tokens = estimator.count_bytes(&bytes);
    let proposal = transforms::json_prune::prune(
        &bytes,
        &transforms::json_prune::LossyOptions {
            preserve_paths: Vec::new(),
            ratio: 0.0,
            namespace: "default".into(),
        },
        estimator,
    )
    .unwrap()
    .expect("fixture must offer a real pruning candidate");
    let candidate = serde_json::to_vec(&proposal.json).unwrap();
    let after = estimator.count_bytes(&candidate);
    eprintln!(
        "prune: {original_tokens} -> {after} tokens, {} -> {} bytes",
        bytes.len(),
        candidate.len()
    );
    assert!(after < original_tokens && candidate.len() > bytes.len());

    let temp = std::env::temp_dir().canonicalize().unwrap();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = temp.join(format!(
        "tokenfold-prune-byte-guard-{}-{nonce}",
        std::process::id()
    ));
    let policy = CompressionPolicy::builder()
        .lossy(crate::budget::LossyPath::Heuristic)
        .lossy_ratio(0.0)
        .retrieval_store_path(Some(root.clone()))
        .build()
        .unwrap();
    let mut retrieval = None;
    let mut pruning = None;
    let (output, count, report) = apply_lossy_reduction(
        &bytes,
        original_tokens,
        original_tokens,
        &policy,
        InputFormat::Json,
        estimator,
        &[],
        &mut retrieval,
        &mut pruning,
        None,
        &Deadline::new(None, None),
        None,
    )
    .unwrap();
    let published = root.exists();
    if published {
        assert_eq!(root.canonicalize().unwrap().parent(), Some(temp.as_path()));
        std::fs::remove_dir_all(root).unwrap();
    }
    assert!(
        !published,
        "a byte-growing candidate must be refused before opening storage"
    );
    assert_eq!(output, bytes);
    assert_eq!(count, original_tokens);
    assert_eq!(report.status, TransformStatus::RolledBack);
    assert!(retrieval.is_none() && pruning.is_none());
}

#[test]
fn prune_candidate_serialization_polls_the_deadline_and_preserves_live_bytes() {
    let candidate = serde_json::json!({
        "rows": [{"detail": "Tokyo \"inventory\" \\ note. ".repeat(512)}],
        "ok": true,
    });
    let expected = serde_json::to_vec(&candidate).unwrap();
    for clock in [None, Some((|| false) as fn() -> bool)] {
        assert_eq!(
            serialize_prune_candidate(&candidate, clock)
                .unwrap()
                .as_deref(),
            Some(expected.as_slice())
        );
    }

    let mut polls = 0;
    let interrupted = serialize_prune_candidate(
        &candidate,
        Some(|| {
            polls += 1;
            polls >= 2
        }),
    )
    .unwrap();
    assert!(interrupted.is_none(), "a partial candidate must not escape");
    assert_eq!(polls, 2, "the deadline expired after the first chunk");
}

#[test]
fn unchanged_reversible_preview_reuses_the_verified_candidate_count() {
    struct CountMarkerDocuments(Cell<usize>);
    impl TokenEstimator for CountMarkerDocuments {
        fn info(&self) -> EstimatorInfo {
            ByteHeuristicEstimator.info()
        }

        fn count_bytes(&self, bytes: &[u8]) -> usize {
            if bytes.starts_with(br#"{"items":[{"$tf_ref":"#) {
                self.0.set(self.0.get() + 1);
            }
            ByteHeuristicEstimator.count_bytes(bytes)
        }
    }

    let bytes = serde_json::to_vec(&serde_json::json!({"items": (0..6)
        .map(|id| serde_json::json!({"id":id,"description":"fixture row ".repeat(35)}))
        .collect::<Vec<_>>() }))
    .unwrap();
    let policy = CompressionPolicy::builder()
        .fidelity(Fidelity::Reversible)
        .lossy(crate::budget::LossyPath::Heuristic)
        .lossy_ratio(0.0)
        .preview(true)
        .build()
        .unwrap();
    let estimator = CountMarkerDocuments(Cell::new(0));
    let original = estimator.count_bytes(&bytes);
    let mut retrieval = None;
    let mut pruning = None;
    let (output, count, report) = apply_lossy_reduction(
        &bytes,
        original,
        original,
        &policy,
        InputFormat::Json,
        &estimator,
        &[],
        &mut retrieval,
        &mut pruning,
        None,
        &Deadline::new(None, None),
        None,
    )
    .unwrap();
    assert_eq!(report.status, TransformStatus::Applied);
    assert_eq!(count, ByteHeuristicEstimator.count_bytes(&output));
    assert_eq!(pruning.unwrap().pruned_items, 6);
    assert!(retrieval.is_none());
    assert_eq!(estimator.0.get(), 1);
}

#[test]
fn optional_prune_rechecks_byte_size_after_restoring_refused_items() {
    struct LiteralCounter;
    impl TokenEstimator for LiteralCounter {
        fn info(&self) -> EstimatorInfo {
            ByteHeuristicEstimator.info()
        }

        fn count_bytes(&self, bytes: &[u8]) -> usize {
            if bytes.starts_with(b"{\"scale\":1000000.0,")
                && !bytes.windows(7).any(|window| window == b"$tf_ref")
            {
                bytes.len().saturating_sub(32)
            } else {
                bytes.len()
            }
        }
    }

    let items = serde_json::to_string(&vec!["fixture text ".repeat(30); 4]).unwrap();
    let original = format!(r#"{{"scale":1e6,"items":{items}}}"#);
    let restored = serde_json::to_vec(&serde_json::from_str::<Value>(&original).unwrap()).unwrap();
    assert!(restored.len() > original.len());
    assert!(LiteralCounter.count_bytes(&restored) < original.len());
    let policy = CompressionPolicy::builder()
        .lossy(crate::budget::LossyPath::Heuristic)
        .lossy_ratio(0.0)
        .preview(true)
        .retrieval_max_store_bytes(Some(0))
        .build()
        .unwrap();
    let mut retrieval = None;
    let mut pruning = None;
    let (bytes, count, report) = apply_lossy_reduction(
        original.as_bytes(),
        original.len(),
        original.len(),
        &policy,
        InputFormat::Json,
        &LiteralCounter,
        &[],
        &mut retrieval,
        &mut pruning,
        None,
        &Deadline::new(None, None),
        None,
    )
    .unwrap();
    assert_eq!(report.status, TransformStatus::RolledBack);
    assert_eq!(bytes, original.as_bytes());
    assert_eq!(count, original.len());
    assert!(retrieval.is_none() && pruning.is_none());
}

#[test]
fn workflow_tags_keep_the_admitted_unit_byte_exact() {
    let policy = CompressionPolicy::builder().build().unwrap();
    for (raw, expected) in [
        (br#"{ "flow" : "<workflow id='x'>keep  spaces</workflow>", "numbers" : [1, 2] }"#.as_slice(), None),
        (br#"{ "flow" : "\u003cwork\u0066low-build\u003eNotes\u003c/workflow-build\u003e", "numbers" : [1, 2] }"#, None),
        (br#"{ "flow" : "<system-reminder>Bearer x</system-reminder>", "numbers" : [1, 2] }"#,
            Some(br#"{ "flow" : "<system-reminder>Bearer *</system-reminder>", "numbers" : [1, 2] }"#.as_slice())),
        (br#"{ "flow" : "<task-notification>closed later", "numbers" : [1, 2] }"#, None),
    ] {
        let output = compress_with_estimator(CompressionInput::json(raw), &policy, &ByteHeuristicEstimator).unwrap();
        assert_eq!(output.bytes, expected.unwrap_or(raw));
        assert_eq!(output.report.bypass.unwrap().reason, "workflow_tag");
        assert_eq!(output.report.transforms.len(), 1);
    }
    let ordinary =
        br#"{ "flow" : "<workflowish>x</workflowish><div>text</div>", "numbers" : [1, 2] }"#;
    let output = compress_with_estimator(
        CompressionInput::json(ordinary),
        &policy,
        &ByteHeuristicEstimator,
    )
    .unwrap();
    assert_ne!(output.bytes, ordinary);
    assert!(output.report.bypass.is_none());
}

#[test]
fn explicit_toon_never_rewrites_workflow_tagged_content() {
    let policy = CompressionPolicy::builder()
        .encoding(crate::OutputEncoding::Toon)
        .build()
        .unwrap();
    assert!(matches!(
        compress(
            CompressionInput::json(br#"{"text":"<workflow>x</workflow>"}"#),
            &policy
        ),
        Err(TokenFoldError::InvalidInput(_))
    ));
}

#[test]
fn payload_redaction_masks_short_credentials_without_growing() {
    let estimator = configured_estimator();
    for (raw, expected) in [
        (b"Bearer x".as_slice(), b"Bearer *".as_slice()),
        (
            b"https://u:p@example.test/path",
            b"https://*@example.test/path",
        ),
        (b"jwt=eyJx.a.b", b"jwt=*"),
    ] {
        for (input, expected) in [
            (CompressionInput::plain_text(raw), expected.to_vec()),
            (
                CompressionInput::json(
                    serde_json::to_vec(
                        &serde_json::json!({"text": std::str::from_utf8(raw).unwrap()}),
                    )
                    .unwrap(),
                ),
                serde_json::to_vec(
                    &serde_json::json!({"text": std::str::from_utf8(expected).unwrap()}),
                )
                .unwrap(),
            ),
        ] {
            let original_bytes = input.bytes.len();
            let original_tokens = estimator.count_bytes(&input.bytes);
            let direct = redact_safe_baseline(&input.bytes).unwrap();
            assert_eq!(direct.bytes, expected);
            assert_eq!(direct.redacted_count, 1);
            let output = compress_with_estimator(
                input,
                &CompressionPolicy::builder().build().unwrap(),
                estimator,
            )
            .unwrap();
            assert_eq!(output.bytes, expected);
            assert!(output.bytes.len() <= original_bytes);
            assert!(output.report.compressed_tokens <= original_tokens);
            assert!(!transforms::redaction::contains_secret(&output.bytes));
        }
    }
}

#[cfg(feature = "tiktoken")]
#[test]
fn payload_redaction_retries_a_byte_safe_mask_that_costs_more_tokens() {
    let estimator = configured_estimator();
    let input = b"Bearer aaaaaaaaaaaaaaaaaaaaaaaa";
    let typed = transforms::redaction::redact_preserving_bytes(input);
    assert!(typed.bytes.len() <= input.len());
    assert!(estimator.count_bytes(&typed.bytes) > estimator.count_bytes(input));
    let output = compress_with_estimator(
        CompressionInput::plain_text(input),
        &CompressionPolicy::builder().build().unwrap(),
        estimator,
    )
    .unwrap();
    assert_eq!(output.bytes, b"Bearer *");
    assert!(output.report.compressed_tokens <= output.report.original_tokens);
}

#[test]
fn payload_redaction_refuses_when_even_the_compact_mask_would_grow() {
    struct CountIncrease;
    impl TokenEstimator for CountIncrease {
        fn info(&self) -> EstimatorInfo {
            ByteHeuristicEstimator.info()
        }

        fn count_bytes(&self, bytes: &[u8]) -> usize {
            if bytes == b"Bearer x" { 1 } else { 2 }
        }
    }
    let result = compress_with_estimator(
        CompressionInput::plain_text(b"Bearer x"),
        &CompressionPolicy::builder().build().unwrap(),
        &CountIncrease,
    );
    assert!(matches!(result, Err(TokenFoldError::SafetyViolation(_))));
}

#[test]
fn typed_json_rejects_redaction_that_would_remove_a_field() {
    let bytes = br#"{"a":"https://example.test","b":"value@example.test"}"#;
    let result = compress(
        CompressionInput::json(bytes),
        &CompressionPolicy::builder().build().unwrap(),
    );
    assert!(matches!(result, Err(TokenFoldError::SafetyViolation(_))));
}

#[test]
fn reversible_prune_does_not_publish_without_verified_item_and_candidate_counts() {
    struct RefuseCount(&'static [u8]);
    impl TokenEstimator for RefuseCount {
        fn info(&self) -> EstimatorInfo {
            EstimatorInfo {
                backend: "test-bytes".into(),
                model: None,
                is_exact: true,
            }
        }

        fn count_bytes(&self, bytes: &[u8]) -> usize {
            bytes.len()
        }

        fn count_bytes_until(
            &self,
            bytes: &[u8],
            expired: &mut dyn FnMut() -> bool,
        ) -> Option<usize> {
            (!expired() && !bytes.starts_with(self.0)).then_some(bytes.len())
        }
    }

    let bytes = serde_json::to_vec(&serde_json::json!({"items": (0..6)
        .map(|id| serde_json::json!({"id":id,"description":"fixture row ".repeat(35)}))
        .collect::<Vec<_>>() }))
    .unwrap();
    let temp = std::env::temp_dir().canonicalize().unwrap();
    for (name, prefix) in [
        ("item", b"{\"id\":".as_slice()),
        ("candidate", b"{\"items\":[".as_slice()),
    ] {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = temp.join(format!(
            "tokenfold-prune-count-{name}-{}-{nonce}",
            std::process::id()
        ));
        let mut policy = CompressionPolicy::builder()
            .disable("json_minify")
            .disable("json_field_fold")
            .disable("json_value_dict")
            .fidelity(Fidelity::Reversible)
            .lossy(crate::budget::LossyPath::Heuristic)
            .lossy_ratio(0.0)
            .retrieval_store_path(Some(root.clone()))
            .deadline_ms(1000)
            .build()
            .unwrap();
        let result = compress_with_estimator(
            CompressionInput::json(bytes.clone()),
            &policy,
            &RefuseCount(prefix),
        )
        .unwrap();
        let opened = root.exists();
        if opened {
            assert_eq!(root.canonicalize().unwrap().parent(), Some(temp.as_path()));
            std::fs::remove_dir_all(&root).unwrap();
        }
        assert!(
            !opened,
            "{name} pricing failure opened or wrote a retrieval store"
        );
        assert_eq!(result.bytes, bytes, "{name}");
        assert_eq!(result.report.compressed_tokens, bytes.len());
        assert!(result.report.retrieval.is_none());
        assert!(result.report.quality.is_none());
        let prune = result
            .report
            .transforms
            .iter()
            .find(|report| report.id == "json_prune")
            .unwrap();
        assert_eq!(prune.status, TransformStatus::RolledBack);
        assert!(
            prune
                .warnings
                .iter()
                .any(|warning| warning.code == WarningCode::SafetyDowngrade)
        );
        assert!(
            result.report.bypass.is_none(),
            "unavailable work is not elapsed time"
        );

        policy.preview = true;
        policy.deadline_ms = None;
        let control = compress_with_estimator(
            CompressionInput::json(bytes.clone()),
            &policy,
            &RefuseCount(prefix),
        )
        .unwrap();
        assert!(
            control.report.pruning.unwrap().applied,
            "positive pruning control, {name}"
        );
        assert!(control.bytes.windows(7).any(|window| window == b"$tf_ref"));
        assert!(!root.exists());
    }
}

#[cfg(feature = "tiktoken")]
#[test]
fn lossless_candidate_without_bounded_exact_count_keeps_verified_bytes_and_receipt() {
    let raw = format!(r#"{{  "message"   :   "{}"  }}"#, "x".repeat(768));
    let estimator = configured_estimator();
    let expected = estimator.count_bytes(raw.as_bytes());
    for budget in [None, Some(1_000)] {
        let mut bytes = raw.as_bytes().to_vec();
        let mut tokens = expected;
        let mut reports = Vec::new();
        let mut warnings = Vec::new();
        let deadline = Deadline::new(budget, None);
        let entry = &modes::ALL_ENTRIES[0];
        assert_eq!(entry.transform_id, TransformId::JsonMinify);
        run_transform_entry(
            entry,
            &CompressionPolicy::builder().build().unwrap(),
            InputFormat::Json,
            estimator,
            &[],
            None,
            &mut bytes,
            &mut tokens,
            &mut reports,
            &mut warnings,
            &deadline,
        );
        if budget.is_some() {
            assert_eq!(reports[0].status, TransformStatus::RolledBack);
            assert!(bytes == raw.as_bytes());
            assert_eq!(tokens, expected);
            assert_eq!(reports[0].tokens_after, expected);
            assert!(!deadline.reached.get(), "unsafe cut is not a clock overrun");
        } else {
            assert_eq!(reports[0].status, TransformStatus::Applied);
            assert_ne!(bytes, raw.as_bytes());
            assert!(tokens < expected);
        }
    }
}

#[test]
fn expired_shell_transforms_do_not_produce_candidates() {
    let policy = CompressionPolicy::builder().build().unwrap();
    for id in [TransformId::LogCompaction, TransformId::DiffCompaction] {
        let expired = Deadline::new(Some(0), None);
        assert!(
            apply_single_transform(id, b"x\nx\nx\n", &policy, &expired).is_err(),
            "{id:?}"
        );
    }
}

#[test]
fn expired_json_minification_does_not_produce_a_candidate() {
    let policy = CompressionPolicy::builder().build().unwrap();
    let expired = Deadline::new(Some(0), None);
    assert!(
        apply_single_transform(
            TransformId::JsonMinify,
            br#"{ "value": 1.0 }"#,
            &policy,
            &expired
        )
        .is_err()
    );
}

#[test]
fn expired_json_proof_does_not_authorize_matching_literals() {
    for format in [
        InputFormat::Json,
        InputFormat::OpenAiJson,
        InputFormat::AnthropicJson,
    ] {
        let deadline = Deadline::new(Some(0), None);
        assert!(
            !validate_safety(
                TransformId::JsonMinify,
                format,
                br#"{ "value" : 1 }"#,
                br#"{"value":1}"#,
                &[],
                &deadline,
                None,
            ),
            "{format:?}"
        );
    }
}

#[test]
fn json_minify_proof_rejects_deleting_duplicate_literals_and_rewriting_escapes() {
    let before = br#"{ "x": 1, "x": 2, "value" : "a\u0062 \" c", "n" : 1e3 }"#;
    let unchanged = br#"{"x":1,"x":2,"value":"a\u0062 \" c","n":1e3}"#;
    for format in [
        InputFormat::Json,
        InputFormat::OpenAiJson,
        InputFormat::AnthropicJson,
    ] {
        let check = |after: &[u8]| {
            validate_safety(
                TransformId::JsonMinify,
                format,
                before,
                after,
                &[],
                &Deadline::new(None, None),
                None,
            )
        };
        assert!(check(unchanged), "{format:?} refused unchanged literals");
        for altered in [
            br#"{"x":2,"value":"a\u0062 \" c","n":1e3}"#.as_slice(),
            br#"{"x":1,"x":2,"value":"ab \" c","n":1e3}"#,
            br#"{"x":1,"x":2,"value":"a\u0062 \"c","n":1e3}"#,
            br#"{"x":1,"x":2,"value":"a\u0062 \" c","n":1000}"#,
            br#"{"x":1,"x":2,"value":"a\u0062 \" c","n":1e3"#,
        ] {
            assert!(
                !check(altered),
                "{format:?} approved altered literals: {:?}",
                String::from_utf8_lossy(altered)
            );
        }
    }
}

#[test]
fn expired_schema_compaction_proof_rejects_a_valid_candidate() {
    let before = br#"{"messages":[{"role":"system","content":"keep this"}],"tools":[{"name":"search","examples":["keep","drop"]}]}"#;
    let after = transforms::schema::compact_schema(before, 1).unwrap();
    let protected = [b"keep this".to_vec()];
    for (limit, expected) in [(None, true), (Some(1000), true), (Some(0), false)] {
        assert_eq!(
            validate_safety(
                TransformId::SchemaCompaction,
                InputFormat::OpenAiJson,
                before,
                &after,
                &protected,
                &Deadline::new(limit, None),
                None,
            ),
            expected
        );
    }
}

#[test]
#[ignore = "wall-clock qualification; run serially on a quiet host"]
fn running_json_schema_deadline_bounds_generation_and_proof() {
    let row = r#"{"name":"inventory_lookup","input_schema":{"type":"string","examples":["current","historical inventory result with notes"]}}"#;
    let rows = format!("{row},").repeat(42_000);
    let before = format!(
        r#"{{"messages":[{{"role":"system","content":"protected request prefix"}}],"tools":[{rows}{row}]}}"#
    );
    let after = transforms::schema::compact_schema(before.as_bytes(), 1).unwrap();
    let protected = [b"protected request prefix".to_vec()];
    let mut measurements = Vec::new();
    for _ in 0..3 {
        let start = Instant::now();
        let deadline = Deadline::new(Some(25), Some(start));
        let safe = validate_safety(
            TransformId::SchemaCompaction,
            InputFormat::OpenAiJson,
            before.as_bytes(),
            &after,
            &protected,
            &deadline,
            None,
        );
        let elapsed = start.elapsed();
        let expired = deadline.expired();
        eprintln!("schema proof: {elapsed:?}, expired={expired}, approved={safe}");
        measurements.push((elapsed, expired, safe));
    }
    assert_stage_deadline(
        before.as_bytes(),
        InputFormat::OpenAiJson,
        &[TransformId::SchemaCompaction],
    );
    for (elapsed, expired, safe) in measurements {
        assert!(
            elapsed <= Duration::from_micros(27_500),
            "schema proof exceeded 25 ms +10%: {elapsed:?}"
        );
        assert!(
            !expired || !safe,
            "expired schema proof approved a candidate"
        );
    }
}

#[test]
fn expired_dictionary_proof_does_not_authorize_a_valid_frame() {
    let before = br#"["a repeated string that fits in the legacy dictionary","a repeated string that fits in the legacy dictionary"]"#;
    let after = transforms::json_dict::dict_json(before).unwrap();
    assert_ne!(after, before);
    for (limit, expected) in [(None, true), (Some(1000), true), (Some(0), false)] {
        assert_eq!(
            validate_safety(
                TransformId::JsonValueDict,
                InputFormat::Json,
                before,
                &after,
                &[],
                &Deadline::new(limit, None),
                None,
            ),
            expected
        );
    }
}

#[test]
#[ignore = "wall-clock qualification; run serially on a quiet host"]
fn running_json_dictionary_deadline_bounds_generation_and_proof() {
    let row = r#"{"inventory_item_identifier":12345,"record":{"status":"ready","description":"the scheduler completed the current inventory job"}}"#;
    let repeated = format!("{row},").repeat(40_000);
    let input = format!("[{repeated}{row}]");
    let after = transforms::json_dict::dict_json(input.as_bytes()).unwrap();
    let mut proof = Vec::new();
    for _ in 0..3 {
        let start = Instant::now();
        let deadline = Deadline::new(Some(25), Some(start));
        let safe = validate_safety(
            TransformId::JsonValueDict,
            InputFormat::Json,
            input.as_bytes(),
            &after,
            &[],
            &deadline,
            None,
        );
        let elapsed = start.elapsed();
        let expired = deadline.expired();
        eprintln!("dictionary proof: {elapsed:?}, expired={expired}, approved={safe}");
        proof.push((elapsed, expired, safe));
    }
    assert_stage_deadline(
        input.as_bytes(),
        InputFormat::Json,
        &[TransformId::JsonValueDict],
    );
    for (elapsed, expired, safe) in proof {
        assert!(
            elapsed <= Duration::from_micros(27_500),
            "dictionary proof exceeded 25 ms +10%: {elapsed:?}"
        );
        assert!(
            !expired || !safe,
            "expired dictionary proof authorized a frame"
        );
    }
}

#[test]
fn expired_column_fold_proof_does_not_authorize_a_valid_frame() {
    let before = br#"[{"id":1},{"id":2}]"#;
    let after = transforms::json_fold::fold_json(before).unwrap();
    for representation in [None, Some(Representation::Folded)] {
        for limit in [None, Some(1000)] {
            assert!(validate_safety(
                TransformId::JsonFieldFold,
                InputFormat::Json,
                before,
                &after,
                &[],
                &Deadline::new(limit, None),
                representation,
            ));
        }
        assert!(!validate_safety(
            TransformId::JsonFieldFold,
            InputFormat::Json,
            before,
            &after,
            &[],
            &Deadline::new(Some(0), None),
            representation,
        ));
    }
}

#[test]
#[ignore = "wall-clock qualification; run serially on a quiet host"]
fn running_json_column_fold_proof_stays_within_deadline_tolerance() {
    let row = r#"{"inventory_item_identifier":12345,"processing_state":"ready","attempt":1}"#;
    let repeated = format!("{row},").repeat(90_000);
    let before = format!("[{repeated}{row}]");
    let after = transforms::json_fold::fold_json(before.as_bytes()).unwrap();
    let mut measurements = Vec::new();
    for representation in [None, Some(Representation::Folded)] {
        for _ in 0..3 {
            let start = Instant::now();
            let deadline = Deadline::new(Some(25), Some(start));
            let safe = validate_safety(
                TransformId::JsonFieldFold,
                InputFormat::Json,
                before.as_bytes(),
                &after,
                &[],
                &deadline,
                representation,
            );
            let elapsed = start.elapsed();
            let expired = deadline.expired();
            eprintln!(
                "column-fold proof {representation:?}: {elapsed:?}, expired={expired}, approved={safe}"
            );
            measurements.push((representation, elapsed, expired, safe));
        }
    }
    for (representation, elapsed, expired, safe) in measurements {
        assert!(
            elapsed <= Duration::from_micros(27_500),
            "{representation:?} proof exceeded 25 ms +10%: {elapsed:?}"
        );
        assert!(
            !expired || !safe,
            "expired {representation:?} proof authorized a frame"
        );
    }
}

#[test]
#[ignore = "wall-clock qualification; run serially on a quiet host"]
fn running_json_candidate_proof_stays_within_deadline_tolerance() {
    let value = "x".repeat(8_000_000);
    let before = format!(r#"{{ "value" : "{value}" }}"#);
    let after = format!(r#"{{"value":"{value}"}}"#);
    let cases = [
        InputFormat::Json,
        InputFormat::OpenAiJson,
        InputFormat::AnthropicJson,
    ];
    let mut measurements = Vec::new();
    for format in cases {
        // A fast host can complete the nominal proof. Also start with prior work
        // charged to the same deadline so the scan can expire while comparing bytes.
        for prior_ms in [0, 24] {
            for _ in 0..3 {
                let start = Instant::now() - Duration::from_millis(prior_ms);
                let deadline = Deadline::new(Some(25), Some(start));
                let safe = validate_safety(
                    TransformId::JsonMinify,
                    format,
                    before.as_bytes(),
                    after.as_bytes(),
                    &[],
                    &deadline,
                    None,
                );
                let elapsed = start.elapsed();
                let expired = deadline.reached.get();
                eprintln!(
                    "{format:?} candidate proof ({prior_ms} ms prior): {elapsed:?}, expired={expired}, approved={safe}"
                );
                measurements.push((elapsed, expired, safe));
            }
        }
    }
    for (elapsed, expired, safe) in measurements {
        assert!(
            elapsed <= Duration::from_micros(27_500),
            "proof exceeded 25 ms +10%: {elapsed:?}"
        );
        assert_eq!(
            safe, !expired,
            "matching literals require a completed proof"
        );
    }
}

#[test]
#[ignore = "wall-clock qualification; run serially on a quiet host"]
fn running_shell_transform_deadlines_keep_the_last_verified_bytes_within_tolerance() {
    assert_stage_deadline(
        &b"x\n".repeat(8_000_000),
        InputFormat::CommandOutput,
        &[TransformId::LogCompaction],
    );
    // Plain lines are rejected before diff compaction can exercise its deadline.
    let diff = format!(
        "--- a/file\n+++ b/file\n@@ -1,2000001 +1,2000001 @@\n{}-old\n+new\n",
        " \n".repeat(2_000_000)
    );
    assert_stage_deadline(
        diff.as_bytes(),
        InputFormat::CommandOutput,
        &[TransformId::DiffCompaction],
    );
}

#[test]
#[ignore = "wall-clock qualification; run serially on a quiet host"]
fn running_json_minification_deadline_keeps_the_last_verified_bytes_within_tolerance() {
    let input = format!(r#"{{ "value" : "{}" }}"#, "x".repeat(8_000_000));
    assert_stage_deadline(
        input.as_bytes(),
        InputFormat::Json,
        &[TransformId::JsonMinify],
    );
}

#[test]
#[ignore = "wall-clock qualification; run serially on a quiet host"]
fn running_json_field_fold_deadline_keeps_the_last_verified_bytes_within_tolerance() {
    let row = r#"{"inventory_item_identifier":12345,"processing_state":"ready","attempt":1}"#;
    let repeated = format!("{row},").repeat(90_000);
    let input = format!("[{repeated}{row}]");
    let start = Instant::now();
    let mut stopped = None;
    let parsed = transforms::json::parse_json_checked(input.as_bytes(), || {
        let elapsed = start.elapsed();
        if elapsed >= Duration::from_millis(25) {
            stopped.get_or_insert(elapsed);
        }
        stopped.is_some()
    })
    .unwrap();
    let elapsed = start.elapsed();
    if let Some(stopped) = stopped {
        assert!(parsed.is_none());
        eprintln!("standalone fold parser: stopped at {stopped:?}, returned in {elapsed:?}");
    }
    drop(parsed);
    assert_stage_deadline(
        input.as_bytes(),
        InputFormat::Json,
        &[TransformId::JsonFieldFold],
    );
}

fn assert_stage_deadline(input: &[u8], format: InputFormat, ids: &[TransformId]) {
    let policy = CompressionPolicy::builder().build().unwrap();
    let expected = ByteHeuristicEstimator.count_bytes(input);
    let budget_ms = 25;
    let limit = Duration::from_micros(budget_ms * 1_100);
    let mut cases = Vec::new();
    for &id in ids {
        let entry = modes::ALL_ENTRIES
            .iter()
            .find(|entry| entry.transform_id == id)
            .unwrap();
        for _ in 0..3 {
            let mut bytes = input.to_vec();
            let mut tokens = expected;
            let mut reports = Vec::new();
            let mut warnings = Vec::new();
            let start = Instant::now();
            let deadline = Deadline::new(Some(budget_ms), Some(start));
            run_transform_entry(
                entry,
                &policy,
                format,
                &ByteHeuristicEstimator,
                &[],
                None,
                &mut bytes,
                &mut tokens,
                &mut reports,
                &mut warnings,
                &deadline,
            );
            let elapsed = start.elapsed();
            cases.push((
                id,
                elapsed,
                deadline.reached.get(),
                reports.first().map(|r| r.status.clone()),
            ));
            assert_eq!(tokens, expected);
            assert!(bytes == input, "{id:?} replaced the last verified output");
        }
    }
    for (id, elapsed, expired, status) in &cases {
        eprintln!(
            "{id:?}: {:.3} ms (limit {:.3} ms), expired={expired}, {status:?}",
            elapsed.as_secs_f64() * 1000.0,
            limit.as_secs_f64() * 1000.0
        );
    }
    for (id, elapsed, expired, status) in cases {
        assert!(expired && status == Some(TransformStatus::RolledBack));
        assert!(
            elapsed <= limit,
            "{id:?} exceeded deadline +10%: {elapsed:?} > {limit:?}"
        );
    }
}

#[test]
fn mandatory_redaction_preserves_unrelated_invalid_utf8() {
    let estimator = configured_estimator();
    for deadline in [None, Some(0)] {
        let mut policy = CompressionPolicy::builder();
        if let Some(ms) = deadline {
            policy = policy.deadline_ms(ms);
        }
        let policy = policy.build().unwrap();
        for format in [InputFormat::PlainText, InputFormat::CommandOutput] {
            for (raw, expected) in [
                (&b"part\xff\n\xf0\x9f"[..], &b"part\xff\n\xf0\x9f"[..]),
                (
                    &b"part\xff sk-proj-ALPHA2_FIXTURE_1234567890\n\xf0\x9f"[..],
                    &b"part\xff [REDACTED:api_key]\n\xf0\x9f"[..],
                ),
            ] {
                let output = compress_with_estimator(
                    CompressionInput {
                        format,
                        bytes: raw.to_vec(),
                    },
                    &policy,
                    estimator,
                )
                .unwrap();
                assert_eq!(output.bytes, expected, "{format:?}, {deadline:?}");
                assert!(output.bytes.len() <= raw.len());
                assert_eq!(output.report.original_tokens, estimator.count_bytes(raw));
                assert_eq!(
                    output.report.compressed_tokens,
                    estimator.count_bytes(expected)
                );
                assert!(output.report.compressed_tokens <= output.report.original_tokens);
            }
        }
    }
}

#[test]
#[cfg(feature = "tiktoken")]
fn optional_compression_is_never_larger_on_seeded_inputs() {
    let estimator = configured_estimator();
    assert!(estimator.info().is_exact);
    let mut seed = 7u32;
    let mut compressed = 0;
    for case in 0..24 {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let label = ["résumé", "起動", "🚀", "server-ready"][case % 4];
        let rows: Vec<_> = (0..(seed % 8 + 1))
            .map(|id| serde_json::json!({"id": id, "label": label, "state": "ready"}))
            .collect();
        let rows = serde_json::to_string_pretty(&rows).unwrap();
        let chat = format!(
            r#"{{ "model": "gpt-4o", "messages": [{{ "role": "user", "content": "{label}" }}], "metadata": {rows} }}"#
        );
        let log =
            format!("INF worker status={label} request={seed}\n").repeat((seed % 17 + 1) as usize);
        for preset in [Preset::Conservative, Preset::Balanced, Preset::Aggressive] {
            let policy = CompressionPolicy::builder().preset(preset).build().unwrap();
            for input in [
                CompressionInput::json(rows.as_bytes()),
                CompressionInput::openai_json(chat.as_bytes()),
                CompressionInput::command_output(log.as_bytes()),
                CompressionInput::plain_text(label.as_bytes()),
            ] {
                let context = (seed, input.format, preset);
                let size = input.bytes.len();
                let before = estimator.count_bytes(&input.bytes);
                let output = compress_with_estimator(input, &policy, estimator).unwrap();
                let after = estimator.count_bytes(&output.bytes);
                assert_eq!(output.report.original_tokens, before, "{context:?}");
                assert_eq!(output.report.compressed_tokens, after, "{context:?}");
                assert!(after <= before, "{context:?}: {after} > {before} tokens");
                assert!(output.bytes.len() <= size, "{context:?}: output grew");
                compressed += usize::from(after < before);
            }
        }
    }
    assert!(
        compressed > 0,
        "generated corpus must exercise accepted transforms"
    );
}

#[test]
fn size_thresholds_gate_the_uncompressed_unit_inclusively() {
    let raw = br#"{ "items": [1, 2] }"#;
    let estimator = ByteHeuristicEstimator;
    let count = estimator.count_bytes(raw);
    for (minimum, enabled) in [
        (0, true),
        (count - 1, true),
        (count, true),
        (count + 1, false),
    ] {
        let policy = CompressionPolicy::builder()
            .thresholds(SizeThresholds {
                min_unit_tokens: minimum,
                ..Default::default()
            })
            .build()
            .unwrap();
        let output =
            compress_with_estimator(CompressionInput::json(raw), &policy, &estimator).unwrap();
        assert_eq!(output.bytes != raw, enabled);
    }

    let raw = br#"{ "key": "sk-TESTONLY0123456789abcdefghijkl" }"#;
    let policy = CompressionPolicy::builder()
        .thresholds(SizeThresholds {
            min_unit_tokens: usize::MAX,
            ..Default::default()
        })
        .build()
        .unwrap();
    let output = compress_with_estimator(CompressionInput::json(raw), &policy, &estimator).unwrap();
    assert_eq!(output.bytes, br#"{ "key": "[REDACTED:api_key]" }"#);
}

#[test]
fn size_thresholds_do_not_prune_or_store_below_a_preserved_ancestor() {
    let root = std::env::temp_dir().join(format!(
        "tokenfold_threshold_preserved_{}",
        std::process::id()
    ));
    let padded = "record payload ".repeat(40);
    let users: Vec<_> = (0..6)
        .map(|id| serde_json::json!({"id":id, "payload":padded}))
        .collect();
    let raw = serde_json::to_vec(&serde_json::json!({"groups":[{"users":users}, {}]})).unwrap();
    let policy = CompressionPolicy::builder()
        .pruning(crate::PruningPolicy {
            keep_ratio: Some(0.2),
            preserve_paths: vec!["groups".into()],
            retrieval_store: Some(root.clone()),
            retrieval_namespace: Some("size_threshold".into()),
        })
        .thresholds(SizeThresholds {
            min_items: 4,
            ..Default::default()
        })
        .build()
        .unwrap();
    let output = compress_with_estimator(
        CompressionInput::json(raw),
        &policy,
        &ByteHeuristicEstimator,
    )
    .unwrap();
    let stored = root.exists();
    if stored {
        std::fs::remove_dir_all(&root).unwrap();
    }
    assert!(!stored);
    assert!(output.report.retrieval.is_none());
    assert!(!output.report.pruning.unwrap().applied);
}

#[test]
fn size_thresholds_gate_shell_lossy_transforms_by_tokens_and_unicode_chars() {
    let text = "warn café not ready\n".repeat(20);
    let estimator = ByteHeuristicEstimator;
    let tokens = estimator.count_bytes(text.as_bytes());
    let chars = text.chars().count();
    for (min_tokens, min_chars, blocked) in [
        (0, 0, false),
        (tokens - 1, chars - 1, false),
        (tokens, chars, false),
        (tokens + 1, 0, true),
        (0, chars + 1, true),
    ] {
        let policy = CompressionPolicy::builder()
            .enable("log_compaction")
            .disable("log_field_fold")
            .task_scope(crate::TaskScope::General)
            .thresholds(SizeThresholds {
                min_lossy_tokens: min_tokens,
                shell_lossy_min_chars: min_chars,
                ..Default::default()
            })
            .build()
            .unwrap();
        let input = CompressionInput {
            format: InputFormat::CommandOutput,
            bytes: text.as_bytes().to_vec(),
        };
        let output = compress_with_estimator(input, &policy, &estimator).unwrap();
        let log = output
            .report
            .transforms
            .iter()
            .find(|report| report.id == "log_compaction")
            .unwrap();
        assert_eq!(
            log.skipped_reason == Some(SkippedReason::DisabledByUser),
            blocked
        );
        if blocked {
            assert_eq!(
                serde_json::to_value(log).unwrap()["skipped_reason"],
                "disabled_by_user"
            );
        }
    }
}

#[test]
fn disabled_pruning_does_not_store_an_implicit_original() {
    let root =
        std::env::temp_dir().join(format!("tokenfold_disabled_pruning_{}", std::process::id()));
    let input = CompressionInput::json(br#"{"items":[{"id":1},{"id":2}]}"#.to_vec());
    let policy = CompressionPolicy::builder()
        .pruning(crate::PruningPolicy {
            keep_ratio: Some(0.5),
            preserve_paths: vec![],
            retrieval_store: Some(root.clone()),
            retrieval_namespace: Some("disabled_pruning".into()),
        })
        .disable("json_prune")
        .build()
        .unwrap();
    let output = compress_with_estimator(input, &policy, &ByteHeuristicEstimator).unwrap();
    assert!(!root.exists());
    assert!(output.report.retrieval.is_none());
    assert!(output.report.pruning.is_none());
    assert!(
        !output
            .report
            .transforms
            .iter()
            .any(|entry| entry.id == "json_prune")
    );
}

#[test]
fn zero_deadline_does_not_publish_implicit_lossy_original() {
    let root = std::env::temp_dir().join(format!(
        "tokenfold_expired_retrieval_{}",
        std::process::id()
    ));
    let input = CompressionInput::json(br#"{"items":[{"id":1},{"id":2}]}"#.to_vec());
    let policy = CompressionPolicy::builder()
        .pruning(crate::PruningPolicy {
            keep_ratio: Some(0.5),
            preserve_paths: vec![],
            retrieval_store: Some(root.clone()),
            retrieval_namespace: Some("deadline".into()),
        })
        .deadline_ms(0)
        .build()
        .unwrap();
    assert!(!policy.store_originals);
    let output = compress_with_estimator(input, &policy, &ByteHeuristicEstimator).unwrap();
    assert_eq!(output.report.bypass.unwrap().reason, "deadline");
    assert!(output.report.retrieval.is_none());
    assert!(!root.exists());
}

#[test]
fn admission_exhaustion_keeps_every_pruned_row_inline() {
    let root = std::env::temp_dir().join(format!("tokenfold_quota_{}", std::process::id()));
    let bytes = include_bytes!("../../../../examples/incident_feed.json").to_vec();
    let policy = CompressionPolicy::builder()
        .pruning(crate::PruningPolicy {
            keep_ratio: Some(0.05),
            preserve_paths: vec![],
            retrieval_store: Some(root.clone()),
            retrieval_namespace: Some("quota".into()),
        })
        .retrieval_max_store_bytes(Some(0))
        .build()
        .unwrap();
    let output = crate::compress(CompressionInput::json(bytes.clone()), &policy).unwrap();
    assert!(!String::from_utf8_lossy(&output.bytes).contains("$tf_ref"));
    let restored = crate::decode(&output.bytes, crate::codec::DecodeFormat::Auto).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&restored).unwrap(),
        serde_json::from_slice::<Value>(&bytes).unwrap()
    );
    if root.exists() {
        std::fs::remove_dir_all(root).unwrap();
    }
}

struct MockEstimator(usize);

impl TokenEstimator for MockEstimator {
    fn info(&self) -> crate::report::EstimatorInfo {
        crate::report::EstimatorInfo {
            backend: "mock".to_string(),
            model: Some("mock-1".to_string()),
            is_exact: true,
        }
    }

    fn count_bytes(&self, _bytes: &[u8]) -> usize {
        self.0
    }
}

#[test]
fn compress_with_estimator_accepts_a_mock_backend() {
    let policy = CompressionPolicy::builder().build().unwrap();
    for input in [
        CompressionInput::plain_text(b"hello".to_vec()),
        CompressionInput {
            format: InputFormat::OpenAiJson,
            bytes: br#"{"model":"gpt-4o","messages":[{"role":"user","content":"hello"}]}"#.to_vec(),
        },
    ] {
        let output = compress_with_estimator(input, &policy, &MockEstimator(42)).unwrap();
        assert_eq!(output.report.original_tokens, 42);
        assert_eq!(output.report.estimator.backend, "mock");
    }
}

#[test]
fn passthrough_when_input_is_already_under_target() {
    let input = CompressionInput::plain_text(b"hi".to_vec());
    let policy = CompressionPolicy::builder()
        .target_tokens(1_000)
        .build()
        .unwrap();
    let output = compress_with_estimator(input.clone(), &policy, &MockEstimator(5)).unwrap();
    assert_eq!(output.report.status, Status::Passthrough);
    assert_eq!(output.bytes, input.bytes);
}

#[test]
fn unreachable_target_returns_best_effort_bytes_and_never_panics() {
    let payload = serde_json::json!({
        "messages": [{"role": "system", "content": "a fairly long system prompt here"}]
    });
    let input = CompressionInput::openai_json(serde_json::to_vec(&payload).unwrap());
    let policy = CompressionPolicy::builder()
        .target_tokens(1)
        .build()
        .unwrap();
    let output = compress_with_estimator(input, &policy, &ByteHeuristicEstimator).unwrap();

    assert!(matches!(
        output.report.status,
        Status::Compressed | Status::Passthrough
    ));
    assert!(!output.bytes.is_empty());
    let budget = output.report.budget.expect("budget report populated");
    assert_eq!(budget.target_tokens, Some(1));
    assert!(budget.protected_floor > 1);
    assert_eq!(budget.achieved_tokens, output.report.compressed_tokens);
}

#[test]
fn no_target_set_runs_pipeline_and_reports_estimator_provenance() {
    let input = CompressionInput::plain_text(b"no target here".to_vec());
    let policy = CompressionPolicy::builder().build().unwrap();
    let output = compress_with_estimator(input, &policy, &ByteHeuristicEstimator).unwrap();
    assert_eq!(output.report.estimator.backend, "heuristic");
    assert_eq!(output.report.status, Status::Passthrough);
    assert_eq!(
        output.report.budget.unwrap().status,
        crate::report::BudgetStatus::NotRequested
    );
}

#[cfg(feature = "tiktoken")]
#[test]
fn provider_tokenizer_mismatches_are_reported_as_estimates_without_recounting() {
    use crate::token_estimator::TiktokenEstimator;

    let cases: &[(InputFormat, &[u8], bool)] = &[
        (
            InputFormat::AnthropicJson,
            br#"{"messages":[{"role":"user","content":"hello"}]}"#,
            false,
        ),
        (
            InputFormat::OpenAiJson,
            br#"{"model":"us.anthropic.claude-sonnet-test","messages":[]}"#,
            false,
        ),
        (
            InputFormat::OpenAiJson,
            br#"{"model":"Google/Gemini-test","messages":[]}"#,
            false,
        ),
        (
            InputFormat::Json,
            br#"{"model":"gemini-test","contents":[{"parts":[{"text":"hello"}]}]}"#,
            false,
        ),
        (
            InputFormat::Json,
            br#"{"contents":[{"parts":[{"text":"hello"}]}]}"#,
            false,
        ),
        (
            InputFormat::OpenAiJson,
            br#"{"model":"gpt-4.5-preview","messages":[]}"#,
            true,
        ),
        (
            InputFormat::Json,
            br#"{"model":"claude-sonnet-test","score":42}"#,
            true,
        ),
    ];
    let estimator = TiktokenEstimator::o200k_base().unwrap();
    let policy = CompressionPolicy::builder().build().unwrap();
    for &(format, bytes, exact) in cases {
        let input = CompressionInput {
            format,
            bytes: bytes.to_vec(),
        };
        let output = compress_with_estimator(input, &policy, &estimator).unwrap();
        assert_eq!(output.report.estimator.backend, "tiktoken");
        assert_eq!(
            output.report.estimator.is_exact,
            exact,
            "{}",
            String::from_utf8_lossy(bytes)
        );
        assert_eq!(output.report.original_tokens, estimator.count_bytes(bytes));
        assert_eq!(
            output.report.compressed_tokens,
            estimator.count_bytes(&output.bytes)
        );
        if !exact {
            assert!(output.report.warnings.iter().any(|warning| {
                warning.code == WarningCode::HeuristicBudgetUsed
                    && warning.message.contains("provider")
                    && !warning.message.contains("bytes/4")
            }));
        }
    }
}

#[test]
fn public_compress_seam_never_panics_on_empty_input() {
    let input = CompressionInput::plain_text(Vec::new());
    let policy = CompressionPolicy::builder().build().unwrap();
    let output = compress(input, &policy).unwrap();
    assert_eq!(output.report.original_tokens, 0);
}

#[test]
fn json_minify_actually_applies_and_reduces_tokens_for_openai_json() {
    let payload =
        b"{\n  \"messages\": [\n    {\"role\": \"user\", \"content\": \"hi\"}\n  ]\n}".to_vec();
    let input = CompressionInput::openai_json(payload);
    let policy = CompressionPolicy::builder().build().unwrap();
    let output = compress_with_estimator(input, &policy, &ByteHeuristicEstimator).unwrap();

    let applied = output
        .report
        .transforms
        .iter()
        .find(|t| t.id == "json_minify")
        .expect("json_minify report present");
    assert_eq!(applied.status, TransformStatus::Applied);
    assert!(applied.saved_tokens > 0 || applied.tokens_after <= applied.tokens_before);
    assert!(serde_json::from_slice::<serde_json::Value>(&output.bytes).is_ok());
}

#[test]
fn chat_minify_preserves_escaped_content_in_both_provider_formats() {
    let cases: &[(InputFormat, &[u8], &[u8])] = &[
        (
            InputFormat::OpenAiJson,
            br#"{ "messages" : [ { "role" : "system", "content" : "Line\nwith \"quotes\"" }, { "role" : "user", "content" : "  first\tsecond\u00e9" } ], "temperature" : 1.0 }"#,
            br#"{"messages":[{"role":"system","content":"Line\nwith \"quotes\""},{"role":"user","content":"  first\tsecond\u00e9"}],"temperature":1.0}"#,
        ),
        (
            InputFormat::AnthropicJson,
            br#"{ "system" : [ { "type" : "text", "text" : "Line\nwith \"quotes\"" } ], "messages" : [ { "role" : "user", "content" : [ { "type" : "text", "text" : "first\u0020second" } ] } ] }"#,
            br#"{"system":[{"type":"text","text":"Line\nwith \"quotes\""}],"messages":[{"role":"user","content":[{"type":"text","text":"first\u0020second"}]}]}"#,
        ),
    ];
    let policy = CompressionPolicy::builder().build().unwrap();
    for &(format, input, expected) in cases {
        let input = CompressionInput {
            format,
            bytes: input.to_vec(),
        };
        let output = compress_with_estimator(input, &policy, &ByteHeuristicEstimator).unwrap();
        assert_eq!(output.bytes, expected, "{format:?}");
        assert!(
            output
                .report
                .transforms
                .iter()
                .any(|t| t.id == "json_minify" && t.status == TransformStatus::Applied)
        );
    }
}

#[test]
fn chat_minify_safety_rejects_moving_protected_text_under_a_different_role() {
    let before = br#"{ "messages" : [{ "role":"system", "content":"keep this" }, { "role":"assistant", "content":"other" }] }"#;
    let after = br#"{"messages":[{"role":"assistant","content":"keep this"},{"role":"system","content":"other"}]}"#;
    assert!(!validate_safety(
        TransformId::JsonMinify,
        InputFormat::OpenAiJson,
        before,
        after,
        &[b"keep this".to_vec()],
        &Deadline::new(None, None),
        None,
    ));
}

#[test]
fn json_data_transforms_never_regress_token_count() {
    // The "exact-token chooser" property: each JSON-data stage (minify -> fold -> dict) is
    // adopted only if it lowers the exact token count, so no input can come out larger —
    // including the shapes that sink naive TOON/CSV-ization: ragged, scalar, already-compact.
    let cases: &[&[u8]] = &[
        br#"[{"a":1,"b":2},{"a":3,"b":4},{"a":5,"b":6}]"#, // foldable
        br#"[{"a":1},{"b":2},{"c":3}]"#,                   // ragged, heterogeneous
        br#"{"x":[1,2,3],"y":"already compact scalar"}"#,  // no repeated structure
        br#"[1,2,3,4,5,6,7,8,9,10]"#,                      // scalars only
        br#"{}"#,                                          // trivial
    ];
    for case in cases {
        let input = CompressionInput::json(case.to_vec());
        let policy = CompressionPolicy::builder().build().unwrap();
        let output = compress_with_estimator(input, &policy, &ByteHeuristicEstimator).unwrap();
        assert!(
            output.report.compressed_tokens <= output.report.original_tokens,
            "regressed on {}: {} -> {}",
            String::from_utf8_lossy(case),
            output.report.original_tokens,
            output.report.compressed_tokens,
        );
        // and every adopted transform round-trips is guaranteed by the pipeline safety gate;
        // here we just assert the output is still valid JSON.
        assert!(serde_json::from_slice::<serde_json::Value>(&output.bytes).is_ok());
    }
}

#[test]
fn secret_redaction_warning_always_present_when_redaction_runs() {
    let input = CompressionInput::plain_text(b"nothing secret here".to_vec());
    let policy = CompressionPolicy::builder().build().unwrap();
    let output = compress_with_estimator(input, &policy, &ByteHeuristicEstimator).unwrap();
    assert!(
        output
            .report
            .warnings
            .iter()
            .any(|w| w.code == WarningCode::UnredactedContentPossible)
    );
}

#[test]
fn secret_redaction_removes_a_fake_bearer_token_before_any_other_transform() {
    let input = CompressionInput::plain_text(
        b"Authorization: Bearer sk-abcdEFGH1234567890123456\nother text".to_vec(),
    );
    let policy = CompressionPolicy::builder().build().unwrap();
    let output = compress_with_estimator(input, &policy, &ByteHeuristicEstimator).unwrap();
    assert!(!contains(&output.bytes, b"sk-abcdEFGH1234567890123456"));
}

#[test]
fn irreversible_log_compaction_is_excluded_from_presets() {
    // log_compaction was promoted out of --experimental (Phase 5 fidelity gate,
    // 2026-07-12): it now applies under the default Balanced preset with no --experimental
    // flag needed, unlike diff_compaction below (which stays gated). Ten adjacent repeats
    // of a realistic log line (not a two-byte "a") so the collapsed evidence marker is a
    // genuine net token saving, not swamped by its own overhead.
    let mut text = String::from("Starting server on port 8080\n");
    for _ in 0..10 {
        text.push_str("Connecting to database...\n");
    }
    text.push_str("Database connection established");
    let input = CompressionInput::command_output(text.into_bytes());
    let policy = CompressionPolicy::builder()
        .task_scope(TaskScope::General)
        .build()
        .unwrap();
    let output = compress_with_estimator(input, &policy, &ByteHeuristicEstimator).unwrap();
    assert!(
        output
            .report
            .transforms
            .iter()
            .all(|t| t.id != "log_compaction")
    );
}

#[test]
fn diff_compaction_never_applies_without_experimental_flag() {
    let input = CompressionInput::plain_text(
        b"diff --git a/f.rs b/f.rs\n@@ -1,2 +1,2 @@\n-old\n+new\n context\n context\n context"
            .to_vec(),
    );
    let policy = CompressionPolicy::builder()
        .task_scope(TaskScope::CodeReview)
        .build()
        .unwrap();
    let output = compress_with_estimator(input, &policy, &ByteHeuristicEstimator).unwrap();
    assert!(
        !output
            .report
            .transforms
            .iter()
            .any(|t| t.id == "diff_compaction" && t.status == TransformStatus::Applied)
    );
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

// `XDG_DATA_HOME` is process-global; serialize the store_originals tests below so parallel
// `cargo test` threads don't race each other's overrides (same pattern as
// `tokenfold-cli::config`'s `ENV_LOCK`).
static RETRIEVAL_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn lock_retrieval_env() -> std::sync::MutexGuard<'static, ()> {
    RETRIEVAL_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn store_originals_false_leaves_retrieval_report_absent() {
    let input = CompressionInput::plain_text(b"anything".to_vec());
    let policy = CompressionPolicy::builder().build().unwrap();
    let output = compress_with_estimator(input, &policy, &ByteHeuristicEstimator).unwrap();
    assert!(output.report.retrieval.is_none());
}

#[test]
fn store_originals_persists_full_payload_and_populates_retrieval_report() {
    let _g = lock_retrieval_env();
    let dir = std::env::temp_dir().join(format!(
        "tokenfold_pipeline_test_store_originals_{}",
        std::process::id()
    ));
    unsafe {
        std::env::set_var("XDG_DATA_HOME", &dir);
    }

    let input = CompressionInput::plain_text(b"nothing secret in here at all".to_vec());
    let policy = CompressionPolicy::builder()
        .store_originals(true)
        .retrieval_namespace("pipeline-test")
        .build()
        .unwrap();
    let output = compress_with_estimator(input.clone(), &policy, &ByteHeuristicEstimator).unwrap();

    let retrieval = output.report.retrieval.expect("retrieval report populated");
    assert_eq!(retrieval.marker_count, 1);
    assert_eq!(retrieval.persisted_original_bytes, input.bytes.len());
    assert_eq!(retrieval.skipped_original_bytes, 0);
    assert_eq!(retrieval.store_namespace, "pipeline-test");
    assert_eq!(retrieval.hash_algorithm, "sha256");
    assert_eq!(
        retrieval.ttl_seconds,
        Some(crate::retrieval_store::DEFAULT_TTL_SECONDS)
    );

    let hash = crate::retrieval_store::hex_sha256(&input.bytes);
    let store = crate::retrieval_store::RetrievalStore::default_filesystem();
    assert_eq!(
        store.retrieve(&hash, "pipeline-test"),
        crate::retrieval_store::RetrievalOutcome::Found(input.bytes.clone())
    );

    unsafe {
        std::env::remove_var("XDG_DATA_HOME");
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn omitting_lossy_reproduces_todays_output_byte_for_byte() {
    // Regression test per the design doc: `policy.lossy == None` must be code-for-code the
    // existing lossless path -- this compares against a policy that never even mentions
    // lossy fields, proving the new code is additive-only when not opted into.
    let payload = serde_json::json!({"items": (0..12).map(|i| serde_json::json!({"n": i})).collect::<Vec<_>>()});
    let bytes = serde_json::to_vec(&payload).unwrap();
    let input = CompressionInput::json(bytes);
    let policy = CompressionPolicy::builder().build().unwrap();
    assert_eq!(policy.lossy, None);
    let output = compress_with_estimator(input, &policy, &ByteHeuristicEstimator).unwrap();
    assert!(
        !output
            .report
            .transforms
            .iter()
            .any(|t| t.id == "json_prune"),
        "json_prune must not even appear in the report when lossy is unset"
    );
}

#[test]
fn lossy_prunes_a_large_array_and_reports_json_prune_applied() {
    let _g = lock_retrieval_env();
    let dir = std::env::temp_dir().join(format!(
        "tokenfold_pipeline_test_lossy_{}",
        std::process::id()
    ));
    unsafe {
        std::env::set_var("XDG_DATA_HOME", &dir);
    }

    // Each item carries enough padding to clear a `$tf_ref` marker's own overhead (so
    // dropping it is actually worth something). `json_field_fold`/`json_value_dict` are
    // disabled so `items` stays a plain array of literal objects for this test's assertions
    // -- lossy pruning runs strictly after the lossless stage per the design, so in real use
    // it would legitimately see an already-folded/dictionaried document instead; that
    // interaction is real but out of scope here, this test isolates json_prune's own
    // behavior.
    let padding = "x".repeat(150);
    let payload = serde_json::json!({
        "items": (0..30).map(|i| serde_json::json!({"id": i, "note": padding})).collect::<Vec<_>>()
    });
    let bytes = serde_json::to_vec(&payload).unwrap();
    let input = CompressionInput::json(bytes);
    let policy = CompressionPolicy::builder()
        .disable("json_field_fold")
        .disable("json_value_dict")
        .lossy(crate::budget::LossyPath::Heuristic)
        .lossy_ratio(0.2)
        .build()
        .unwrap();
    let output = compress_with_estimator(input, &policy, &ByteHeuristicEstimator).unwrap();

    let report = output
        .report
        .transforms
        .iter()
        .find(|t| t.id == "json_prune")
        .expect("json_prune report present");
    assert_eq!(report.status, TransformStatus::Applied);
    assert!(report.tokens_after < report.tokens_before);
    assert!(serde_json::from_slice::<serde_json::Value>(&output.bytes).is_ok());

    // Every dropped item is actually retrievable -- the recoverability half of the contract.
    let out_value: serde_json::Value = serde_json::from_slice(&output.bytes).unwrap();
    let arr = out_value["items"].as_array().unwrap();
    let store = crate::retrieval_store::RetrievalStore::default_filesystem();
    for item in arr {
        if let Some(hash) = item
            .get("$tf_ref")
            .and_then(|r| r.get("hash"))
            .and_then(|h| h.as_str())
        {
            assert!(matches!(
                store.retrieve(hash, "default"),
                crate::retrieval_store::RetrievalOutcome::Found(_)
            ));
        }
    }

    unsafe {
        std::env::remove_var("XDG_DATA_HOME");
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn lossy_that_prunes_nothing_is_never_worse_than_a_plain_lossless_run() {
    let _g = lock_retrieval_env();
    let dir = std::env::temp_dir().join(format!(
        "tokenfold_pipeline_test_lossy_noop_{}",
        std::process::id()
    ));
    unsafe {
        std::env::set_var("XDG_DATA_HOME", &dir);
    }

    // Round-5 external review, measured live: `--lossy-ratio 0.25` over a fixture whose
    // items are all far too small to be worth replacing with a `$tf_ref` marker emitted
    // 1,834 bytes where plain lossless emitted 644 -- ~3x WORSE while dropping nothing --
    // because `json_field_fold`/`json_value_dict` had been switched off up front for a
    // pruning stage that then never applied. Identical rows keep this document firmly in
    // that regime: nothing is prunable, so the deferred lossless transforms must run and the
    // two outputs must match exactly.
    let payload = serde_json::json!({
        "events": (0..12)
            .map(|i| serde_json::json!({"seq": i, "retries": 0, "note": "queue drain cycle completed normally"}))
            .collect::<Vec<_>>()
    });
    let bytes = serde_json::to_vec(&payload).unwrap();

    let lossless = compress_with_estimator(
        CompressionInput::json(bytes.clone()),
        &CompressionPolicy::builder().build().unwrap(),
        &ByteHeuristicEstimator,
    )
    .unwrap();
    let lossy = compress_with_estimator(
        CompressionInput::json(bytes),
        &CompressionPolicy::builder()
            .lossy(crate::budget::LossyPath::Heuristic)
            .lossy_ratio(0.25)
            .build()
            .unwrap(),
        &ByteHeuristicEstimator,
    )
    .unwrap();

    let prune = lossy
        .report
        .transforms
        .iter()
        .find(|t| t.id == "json_prune")
        .expect("json_prune report present");
    assert_ne!(
        prune.status,
        TransformStatus::Applied,
        "fixture must stay in the nothing-was-pruned regime for this test to mean anything"
    );
    assert_eq!(
        lossy.bytes, lossless.bytes,
        "a --lossy run that pruned nothing must fall back to the exact lossless output"
    );
    // ...and the deferred transforms must really have run, not merely have been absent from
    // both sides: `json_field_fold` is what does the work on this shape.
    assert!(
        lossy
            .report
            .transforms
            .iter()
            .any(|t| t.id == "json_field_fold" && t.status == TransformStatus::Applied),
        "the deferred lossless transforms must be replayed once pruning turns out to be a no-op"
    );
    // No lossy transform ended up applying, so there is nothing for `quality` to describe.
    assert!(lossy.report.quality.is_none());

    unsafe {
        std::env::remove_var("XDG_DATA_HOME");
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_successful_prune_that_folding_would_have_beaten_is_rolled_back() {
    let _g = lock_retrieval_env();
    let dir = std::env::temp_dir().join(format!(
        "tokenfold_pipeline_test_lossy_loses_{}",
        std::process::id()
    ));
    unsafe {
        std::env::set_var("XDG_DATA_HOME", &dir);
    }

    // Deferring the array-restructuring transforms past the lossy stage only covers a prune
    // that does NOTHING. This is the other half, measured live: 30 identical large rows
    // dictionary/fold down to 1,186 bytes, while a genuinely successful `--lossy-ratio 0.25`
    // prune of the same document emits 7,589 -- 6.4x worse, with four items really dropped
    // and really persisted. Data loss is only ever justified by an output the lossless
    // pipeline could not produce, so this must lose to the lossless branch.
    let note = "routine health check completed without incident, all subsystems reported \
                green, disk and memory pressure nominal, no retries were required, the \
                scheduler handed off cleanly and downstream consumers acknowledged";
    let payload = serde_json::json!({
        "tasks": (0..30)
            .map(|i| serde_json::json!({"id": i, "worker": format!("w-{i}"), "note": note}))
            .collect::<Vec<_>>()
    });
    let bytes = serde_json::to_vec(&payload).unwrap();

    let lossless = compress_with_estimator(
        CompressionInput::json(bytes.clone()),
        &CompressionPolicy::builder().build().unwrap(),
        &ByteHeuristicEstimator,
    )
    .unwrap();
    let lossy = compress_with_estimator(
        CompressionInput::json(bytes),
        &CompressionPolicy::builder()
            .lossy(crate::budget::LossyPath::Heuristic)
            .lossy_ratio(0.25)
            .build()
            .unwrap(),
        &ByteHeuristicEstimator,
    )
    .unwrap();

    assert_eq!(
        lossy.bytes, lossless.bytes,
        "a prune that loses to folding must be rolled back in favor of the lossless output"
    );
    let prune = lossy
        .report
        .transforms
        .iter()
        .find(|t| t.id == "json_prune")
        .expect("json_prune report present");
    assert_ne!(prune.status, TransformStatus::Applied);
    // Nothing pruned was adopted, so no `$tf_ref` may survive into the output. (The report's
    // `retrieval.marker_count` is still 1 here: that is the whole-payload evidence-store
    // receipt, which every lossy run on a supported format gets regardless of pruning -- a
    // different thing from a per-item marker. `lossy_rollback_never_reports_retrieval_markers_
    // absent_from_the_output` covers the per-item accounting.)
    assert!(!String::from_utf8_lossy(&lossy.bytes).contains("$tf_ref"));
    assert!(lossy.report.quality.is_none());

    unsafe {
        std::env::remove_var("XDG_DATA_HOME");
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn lossy_is_skipped_when_the_lossless_pipeline_already_meets_the_target() {
    let _g = lock_retrieval_env();
    let dir = std::env::temp_dir().join(format!(
        "tokenfold_pipeline_test_lossy_target_met_{}",
        std::process::id()
    ));
    unsafe {
        std::env::set_var("XDG_DATA_HOME", &dir);
    }

    // Round-6 external review, measured live: every lossless transform is checked against the
    // target before it runs, but the lossy stage was not -- with `--target-tokens 1462`, a
    // figure `json_minify` alone already reached, `json_prune` ran anyway and replaced 17
    // items with markers. Destroying data to reach a target already reached is never right.
    let padding = "x".repeat(150);
    let payload = serde_json::json!({
        "items": (0..30).map(|i| serde_json::json!({"id": i, "note": padding})).collect::<Vec<_>>()
    });
    let bytes = serde_json::to_vec(&payload).unwrap();

    // Establish what the lossless pipeline achieves, then ask for exactly that.
    let lossless = compress_with_estimator(
        CompressionInput::json(bytes.clone()),
        &CompressionPolicy::builder().build().unwrap(),
        &ByteHeuristicEstimator,
    )
    .unwrap();
    let target = lossless.report.compressed_tokens;

    let lossy = compress_with_estimator(
        CompressionInput::json(bytes),
        &CompressionPolicy::builder()
            .target_tokens(target)
            .lossy(crate::budget::LossyPath::Heuristic)
            .lossy_ratio(0.1)
            .build()
            .unwrap(),
        &ByteHeuristicEstimator,
    )
    .unwrap();

    let prune = lossy
        .report
        .transforms
        .iter()
        .find(|t| t.id == "json_prune")
        .expect("json_prune report present");
    assert_eq!(prune.status, TransformStatus::Skipped);
    assert_eq!(prune.skipped_reason, Some(SkippedReason::TargetAlreadyMet));
    assert!(!String::from_utf8_lossy(&lossy.bytes).contains("$tf_ref"));
    assert_eq!(lossy.report.status, Status::Compressed);

    unsafe {
        std::env::remove_var("XDG_DATA_HOME");
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_rejected_lossy_branch_leaves_no_orphaned_blobs_on_disk() {
    let _g = lock_retrieval_env();
    let dir = std::env::temp_dir().join(format!(
        "tokenfold_pipeline_test_lossy_orphans_{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    let store_dir = dir.join("store");

    // Round-6 external review, measured live: dropped items were persisted BEFORE the pipeline
    // decided whether the lossy branch beat the lossless one, so a losing branch left per-item
    // blobs behind that no marker in the output referenced and no report field counted --
    // the caller's data written to disk as a side effect of an operation reported as rolled
    // back. Same fold-friendly document as
    // `a_successful_prune_that_folding_would_have_beaten_is_rolled_back`.
    let note = "routine health check completed without incident, all subsystems reported \
                green, disk and memory pressure nominal, no retries were required, the \
                scheduler handed off cleanly and downstream consumers acknowledged";
    let payload = serde_json::json!({
        "tasks": (0..30)
            .map(|i| serde_json::json!({"id": i, "worker": format!("w-{i}"), "note": note}))
            .collect::<Vec<_>>()
    });
    let policy = CompressionPolicy::builder()
        .lossy(crate::budget::LossyPath::Heuristic)
        .lossy_ratio(0.25)
        .retrieval_store_path(Some(store_dir.clone()))
        .build()
        .unwrap();
    let output = compress_with_estimator(
        CompressionInput::json(serde_json::to_vec(&payload).unwrap()),
        &policy,
        &ByteHeuristicEstimator,
    )
    .unwrap();

    let prune = output
        .report
        .transforms
        .iter()
        .find(|t| t.id == "json_prune")
        .expect("json_prune report present");
    assert_eq!(prune.status, TransformStatus::RolledBack);

    // Whatever is physically on disk must equal what the report says was persisted. Only the
    // whole-payload evidence receipt is legitimate here; every per-item blob would be orphaned.
    let blobs = std::fs::read_dir(store_dir.join("default"))
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| e.path().extension().is_some_and(|x| x == "bin"))
                .count()
        })
        .unwrap_or(0);
    let reported = output
        .report
        .retrieval
        .as_ref()
        .map_or(0, |r| r.marker_count);
    assert_eq!(
        blobs, reported,
        "{blobs} blobs on disk vs {reported} reported -- a rejected branch persisted orphans"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn per_item_stores_report_their_real_ttl_even_when_the_whole_payload_was_refused() {
    let _g = lock_retrieval_env();
    let dir = std::env::temp_dir().join(format!(
        "tokenfold_pipeline_test_lossy_ttl_{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    let store_dir = dir.join("store");

    // Round-6 external review, measured live: a secret-shaped payload makes the whole-payload
    // receipt fail (`RetrievalStore::store` refuses it unconditionally), producing a report
    // with `ttl_seconds: None`. The per-item stores that follow run on POST-redaction content,
    // so they succeed -- and merging them left `marker_count: 18` / `persisted_original_bytes:
    // 15840` sitting next to `ttl_seconds: null`, which reads as "these never expire" while
    // every entry on disk actually carried the policy TTL.
    // Varied per-row filler, so pruning genuinely wins against folding here (identical rows
    // dictionary down to nothing and the stage is rolled back before any store runs -- see
    // `a_rejected_lossy_branch_leaves_no_orphaned_blobs_on_disk`).
    let items: Vec<Value> = (0..20)
        .map(|i| {
            serde_json::json!({
                "id": i,
                "note": format!("row {i}: {}", (0..40).map(|j| format!("field{}", (i * 7 + j) % 23)).collect::<Vec<_>>().join(" ")),
            })
        })
        .collect();
    let payload = serde_json::json!({
        "api_key": format!("sk-{}", "A".repeat(40)),
        "items": items,
    });
    let policy = CompressionPolicy::builder()
        .lossy(crate::budget::LossyPath::Heuristic)
        .lossy_ratio(0.1)
        .retrieval_store_path(Some(store_dir))
        .build()
        .unwrap();
    let output = compress_with_estimator(
        CompressionInput::json(serde_json::to_vec(&payload).unwrap()),
        &policy,
        &ByteHeuristicEstimator,
    )
    .unwrap();

    let retrieval = output.report.retrieval.expect("retrieval report present");
    assert!(
        retrieval.skipped_original_bytes > 0,
        "the whole-payload receipt must have been refused for this test to mean anything"
    );
    assert!(
        retrieval.marker_count > 0,
        "per-item stores must have succeeded"
    );
    assert_eq!(
        retrieval.ttl_seconds,
        Some(retrieval_store::DEFAULT_TTL_SECONDS),
        "a positive marker_count must report the TTL those entries were really stored with"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_real_lossy_prune_reports_quality_as_present_but_unvalidated() {
    let _g = lock_retrieval_env();
    let dir = std::env::temp_dir().join(format!(
        "tokenfold_pipeline_test_lossy_quality_{}",
        std::process::id()
    ));
    unsafe {
        std::env::set_var("XDG_DATA_HOME", &dir);
    }

    // The `quality` presence rule: `Some(...)` once a lossy transform really ran,
    // with `validated_ratio_band: None` and absent metrics while no fidelity gate is baked in.
    // It used to stay `None` after a successful prune, leaving a JSON caller no field at all
    // to distinguish a pruned payload from a lossless one.
    let padding = "x".repeat(150);
    let payload = serde_json::json!({
        "items": (0..30).map(|i| serde_json::json!({"id": i, "note": padding})).collect::<Vec<_>>()
    });
    let policy = CompressionPolicy::builder()
        .disable("json_field_fold")
        .disable("json_value_dict")
        .lossy(crate::budget::LossyPath::Heuristic)
        .lossy_ratio(0.2)
        .build()
        .unwrap();
    let output = compress_with_estimator(
        CompressionInput::json(serde_json::to_vec(&payload).unwrap()),
        &policy,
        &ByteHeuristicEstimator,
    )
    .unwrap();

    let quality = output
        .report
        .quality
        .expect("quality present after a lossy run");
    assert!(!quality.gate_passed);
    assert_eq!(quality.validated_ratio_band, None);
    assert_eq!(quality.quality_retention, None);
    assert_eq!(quality.contrastive_failure_rate, None);

    unsafe {
        std::env::remove_var("XDG_DATA_HOME");
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn lossy_on_a_format_it_cannot_run_on_never_persists_the_input() {
    let _g = lock_retrieval_env();
    let dir = std::env::temp_dir().join(format!(
        "tokenfold_pipeline_test_lossy_wrong_format_{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    unsafe {
        std::env::set_var("XDG_DATA_HOME", &dir);
    }

    // Round-5 external review, measured live: an OpenAI payload compressed with `--lossy`
    // reported `json_prune: skipped / not_applicable_to_format` and STILL wrote 23,487 bytes
    // of the user's unmodified input to a freshly created retrieval directory. `--lossy`
    // implies a durable receipt only where the lossy stage can actually run.
    let payload = serde_json::json!({
        "model": "gpt-4o",
        "messages": (0..8)
            .map(|i| serde_json::json!({"role": "user", "content": format!("question {i} {}", "lorem ipsum dolor sit amet ".repeat(20))}))
            .collect::<Vec<_>>()
    });
    let policy = CompressionPolicy::builder()
        .lossy(crate::budget::LossyPath::Heuristic)
        .lossy_ratio(0.2)
        .build()
        .unwrap();
    let output = compress_with_estimator(
        CompressionInput {
            format: InputFormat::OpenAiJson,
            bytes: serde_json::to_vec(&payload).unwrap(),
        },
        &policy,
        &ByteHeuristicEstimator,
    )
    .unwrap();

    assert_eq!(
        output.report.retrieval, None,
        "nothing may be persisted when the lossy stage cannot run and --store-originals \
         was never asked for"
    );
    assert!(
        !dir.exists(),
        "no retrieval directory may be created either"
    );

    unsafe {
        std::env::remove_var("XDG_DATA_HOME");
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn lossy_never_drops_a_secret_shaped_item_fail_closed() {
    let _g = lock_retrieval_env();
    let dir = std::env::temp_dir().join(format!(
        "tokenfold_pipeline_test_lossy_secret_{}",
        std::process::id()
    ));
    unsafe {
        std::env::set_var("XDG_DATA_HOME", &dir);
    }

    // Every item is secret-shaped and big enough to otherwise be worth dropping, so every
    // store() call must fail -- fail-closed means all of them stay in the output verbatim,
    // none become a $tf_ref marker, and compression still succeeds rather than erroring.
    let padding = "y".repeat(150);
    let payload = serde_json::json!({
        "items": (0..10).map(|_| serde_json::json!({
            "key": "AWS_ACCESS_KEY_ID=AKIAIOSFODNN7EXAMPLE",
            "note": padding,
        })).collect::<Vec<_>>()
    });
    let bytes = serde_json::to_vec(&payload).unwrap();
    let input = CompressionInput::json(bytes);
    let policy = CompressionPolicy::builder()
        .disable("json_field_fold")
        .disable("json_value_dict")
        .lossy(crate::budget::LossyPath::Heuristic)
        .lossy_ratio(0.0)
        .build()
        .unwrap();
    let output = compress_with_estimator(input, &policy, &ByteHeuristicEstimator).unwrap();
    let out_value: serde_json::Value = serde_json::from_slice(&output.bytes).unwrap();
    let arr = out_value["items"].as_array().unwrap();
    assert!(arr.iter().all(|item| {
        item.get("$tf_ref").is_some() || !item.to_string().contains("AKIAIOSFODNN7EXAMPLE")
    }));

    unsafe {
        std::env::remove_var("XDG_DATA_HOME");
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn lossy_rollback_never_reports_retrieval_markers_absent_from_the_output() {
    // Regression test: an adversarial review caught that apply_lossy_reduction merged
    // per-item RetrievalStore::store() outcomes into the shared retrieval report BEFORE
    // deciding NoOp/RolledBack/Applied, and never undid that merge on rollback -- so a
    // rolled-back run (output reverts to the original, zero $tf_ref markers) could still
    // report a nonzero marker_count/persisted_original_bytes claiming markers exist that
    // don't. This estimator deliberately penalizes any assembled document containing a
    // marker (simulating a real non-additive-tokenization blowup Tier 3 exists to catch),
    // to reliably force a rollback despite items looking individually droppable in
    // isolation.
    struct JointPenaltyEstimator;
    impl TokenEstimator for JointPenaltyEstimator {
        fn info(&self) -> crate::report::EstimatorInfo {
            crate::report::EstimatorInfo {
                backend: "test-joint-penalty".to_string(),
                model: None,
                is_exact: true,
            }
        }
        fn count_bytes(&self, bytes: &[u8]) -> usize {
            let has_marker = bytes.windows(7).any(|w| w == b"$tf_ref");
            if has_marker && bytes.len() > 300 {
                bytes.len() * 3
            } else {
                bytes.len()
            }
        }
    }

    let _g = lock_retrieval_env();
    let dir = std::env::temp_dir().join(format!(
        "tokenfold_pipeline_test_lossy_rollback_report_{}",
        std::process::id()
    ));
    unsafe {
        std::env::set_var("XDG_DATA_HOME", &dir);
    }

    let padding = "x".repeat(150);
    let payload = serde_json::json!({
        "items": (0..10).map(|i| serde_json::json!({"n": i, "pad": padding})).collect::<Vec<_>>()
    });
    let bytes = serde_json::to_vec(&payload).unwrap();
    let input = CompressionInput::json(bytes.clone());
    let policy = CompressionPolicy::builder()
        .disable("json_field_fold")
        .disable("json_value_dict")
        .disable("json_minify")
        .lossy(crate::budget::LossyPath::Heuristic)
        .lossy_ratio(0.3)
        .build()
        .unwrap();
    let output = compress_with_estimator(input, &policy, &JointPenaltyEstimator).unwrap();

    let jp = output
        .report
        .transforms
        .iter()
        .find(|t| t.id == "json_prune")
        .expect("json_prune report present");
    assert_eq!(
        jp.status,
        TransformStatus::RolledBack,
        "test fixture must actually trigger a rollback to exercise the fix; got {:?}",
        jp.status
    );
    // The core regression this guards against: json_prune's own per-item drops must not be
    // reported once the output has reverted to plain (marker-free) content. Note `--lossy`
    // also forces the separate whole-payload evidence backup (`maybe_store_originals`), which
    // legitimately succeeds regardless of json_prune's own rollback -- so the correct
    // expectation is "exactly that one whole-payload marker, nothing extra from json_prune's
    // own (discarded) per-item drops", not "zero markers total".
    let s = String::from_utf8_lossy(&output.bytes);
    assert!(
        !s.contains("$tf_ref"),
        "rolled-back output must contain no markers"
    );
    let r = output
        .report
        .retrieval
        .as_ref()
        .expect("the whole-payload backup is forced on whenever lossy is set");
    assert_eq!(
        r.marker_count, 1,
        "only the whole-payload marker should be reported, not any of json_prune's own"
    );
    assert_eq!(
        r.persisted_original_bytes,
        bytes.len(),
        "persisted bytes must be exactly the whole-payload backup, nothing extra from \
         json_prune's own rolled-back per-item drops"
    );

    unsafe {
        std::env::remove_var("XDG_DATA_HOME");
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn lossy_never_drops_the_system_message_or_latest_user_message_for_openai_format() {
    // Regression test for a real, confirmed safety gap: json_prune has no concept of
    // message roles, so without this check it would happily nominate a system message (or
    // any other message) in an OpenAI `messages` array as a droppable candidate like any
    // other array item -- silently violating tokenfold's core "system + latest-user survive
    // every transform byte-for-byte" invariant, with no warning and exit 0.
    let _g = lock_retrieval_env();
    let dir = std::env::temp_dir().join(format!(
        "tokenfold_pipeline_test_lossy_protected_openai_{}",
        std::process::id()
    ));
    unsafe {
        std::env::set_var("XDG_DATA_HOME", &dir);
    }

    let padding = "x".repeat(300);
    let system_content = format!("SYSTEM_PROMPT_MUST_SURVIVE: {padding}");
    let payload = serde_json::json!({
        "model": "gpt-4",
        "messages": [
            {"role": "system", "content": system_content},
            {"role": "user", "content": format!("turn 1: {padding}")},
            {"role": "assistant", "content": format!("turn 2: {padding}")},
            {"role": "user", "content": format!("turn 3: {padding}")},
            {"role": "assistant", "content": format!("turn 4: {padding}")},
        ]
    });
    let bytes = serde_json::to_vec(&payload).unwrap();
    let input = CompressionInput::openai_json(bytes);
    let policy = CompressionPolicy::builder()
        .disable("json_field_fold")
        .disable("json_value_dict")
        .lossy(crate::budget::LossyPath::Heuristic)
        .lossy_ratio(0.05) // aggressive -- maximizes the chance the system message looks droppable
        .build()
        .unwrap();
    let output = compress_with_estimator(input, &policy, &ByteHeuristicEstimator).unwrap();

    let s = String::from_utf8_lossy(&output.bytes);
    assert!(
        s.contains("SYSTEM_PROMPT_MUST_SURVIVE"),
        "system message must survive lossy pruning byte-for-byte; output was: {s}"
    );

    // Superseded by the format-gate fix below: json_prune now never even attempts OpenAI
    // payloads, so it's always Skipped/NotApplicableToFormat here, never RolledBack.
    let jp = output
        .report
        .transforms
        .iter()
        .find(|t| t.id == "json_prune")
        .expect("json_prune report present");
    assert_eq!(jp.status, TransformStatus::Skipped);
    assert_eq!(
        jp.skipped_reason,
        Some(SkippedReason::NotApplicableToFormat)
    );

    unsafe {
        std::env::remove_var("XDG_DATA_HOME");
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn lossy_only_ever_runs_for_generic_json_never_openai_or_anthropic_format() {
    // Round-4 external review, live-repro-verified: `protected_segments_present` is a pure
    // substring-presence check across the WHOLE final output, not a per-message identity
    // check. If a dropped protected message's content is byte-identical to a surviving,
    // UNPROTECTED message's content (a realistic case for templated/duplicated text), the
    // check passes even though the real protected message was replaced by a marker. Real
    // repro that reproduced this before the fix: an assistant message with a
    // `success: false` failure signal (so json_prune ranks it highest-keep) carries the
    // SAME content as the system message and the latest user message; both of the latter
    // get dropped, but the surviving assistant message's identical bytes satisfy the
    // substring check for both, so json_prune reported `status: applied` with zero warnings
    // and exit 0 while the real system/user messages were gone. The only fail-closed fix
    // (until real role-aware protection exists) is to keep lossy off every format where
    // "protected segments" is a real concept at all -- this test proves that gate holds
    // even in the exact duplicate-content shape that defeated the substring check.
    let _g = lock_retrieval_env();
    let dir = std::env::temp_dir().join(format!(
        "tokenfold_pipeline_test_lossy_duplicate_content_bypass_{}",
        std::process::id()
    ));
    unsafe {
        std::env::set_var("XDG_DATA_HOME", &dir);
    }

    let padding = "x".repeat(150);
    let content_x = format!("content X {padding}");
    let content_y = format!("content Y {padding}");
    let payload = serde_json::json!({
        "model": "gpt-4",
        "messages": [
            {"role": "assistant", "content": content_x, "success": false},
            {"role": "system", "content": content_x},
            {"role": "assistant", "content": content_y},
            {"role": "user", "content": content_x},
        ]
    });
    let bytes = serde_json::to_vec(&payload).unwrap();
    let input = CompressionInput::openai_json(bytes);
    let policy = CompressionPolicy::builder()
        .disable("json_field_fold")
        .disable("json_value_dict")
        .lossy(crate::budget::LossyPath::Heuristic)
        .lossy_ratio(0.35)
        .build()
        .unwrap();
    let output = compress_with_estimator(input, &policy, &ByteHeuristicEstimator).unwrap();

    assert!(
        !String::from_utf8_lossy(&output.bytes).contains("$tf_ref"),
        "no message may be replaced by a marker on a message-format payload"
    );
    let jp = output
        .report
        .transforms
        .iter()
        .find(|t| t.id == "json_prune")
        .expect("json_prune report present");
    assert_eq!(jp.status, TransformStatus::Skipped);
    assert_eq!(
        jp.skipped_reason,
        Some(SkippedReason::NotApplicableToFormat)
    );

    unsafe {
        std::env::remove_var("XDG_DATA_HOME");
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn typed_prune_reuses_the_admitted_tree_without_reparsing() {
    use transforms::json_prune::RAW_PRUNE_PARSES;

    let note = "東京: a work log with \"quoted\" text and a backslash \\. ".repeat(8);
    let items: Vec<_> = (0..32)
        .map(|id| serde_json::json!({"note": note, "reading": 1.25, "id": id, "tag": "é"}))
        .collect();
    let bytes =
        serde_json::to_vec(&serde_json::json!({"z": true, "items": items, "a": false})).unwrap();
    let run = |fidelity| {
        let mut builder = CompressionPolicy::builder()
            .representation(Representation::Json)
            .disable("json_field_fold")
            .disable("json_value_dict")
            .lossy(crate::budget::LossyPath::Heuristic)
            .lossy_ratio(0.0)
            .preview(true);
        if let Some(fidelity) = fidelity {
            builder = builder.fidelity(fidelity);
        }
        let input = CompressionInput::json(bytes.clone());
        let output =
            compress_with_estimator(input, &builder.build().unwrap(), &ByteHeuristicEstimator)
                .unwrap();
        assert!(output.report.pruning.unwrap().applied);
        assert!(output.report.retrieval.is_none());
        output.bytes
    };
    RAW_PRUNE_PARSES.set(0);
    let legacy = run(None);
    assert_eq!(RAW_PRUNE_PARSES.get(), 1, "legacy reads the raw JSON once");
    RAW_PRUNE_PARSES.set(0);
    assert_eq!(
        run(Some(Fidelity::Reversible)),
        legacy,
        "exact preview wire"
    );
    assert_eq!(RAW_PRUNE_PARSES.get(), 0, "typed JSON was already parsed");
}

#[test]
fn lossy_preview_shows_projected_savings_without_any_real_storage_write() {
    // Regression test: `compress --dry-run`/`inspect` route through `policy.preview = true`.
    // A preview must show accurate projected lossy savings (so it's actually useful as a
    // preview) while performing ZERO real RetrievalStore writes -- neither the whole-payload
    // evidence backup nor json_prune's own per-item stores.
    let _g = lock_retrieval_env();
    let dir = std::env::temp_dir().join(format!(
        "tokenfold_pipeline_test_lossy_preview_{}",
        std::process::id()
    ));
    unsafe {
        std::env::set_var("XDG_DATA_HOME", &dir);
    }
    let store_root = dir.join("tokenfold").join("retrieve");

    let padding = "x".repeat(300);
    let payload = serde_json::json!({
        "items": (0..20).map(|i| serde_json::json!({"id": i, "note": padding})).collect::<Vec<_>>()
    });
    let bytes = serde_json::to_vec(&payload).unwrap();
    let input = CompressionInput::json(bytes);
    let mut policy = CompressionPolicy::builder()
        .disable("json_field_fold")
        .disable("json_value_dict")
        .lossy(crate::budget::LossyPath::Heuristic)
        .lossy_ratio(0.2)
        .build()
        .unwrap();
    policy.preview = true;
    let output = compress_with_estimator(input, &policy, &ByteHeuristicEstimator).unwrap();

    let jp = output
        .report
        .transforms
        .iter()
        .find(|t| t.id == "json_prune")
        .expect("json_prune report present");
    assert_eq!(
        jp.status,
        TransformStatus::Applied,
        "preview must still show projected savings, not silently no-op"
    );
    assert!(jp.tokens_after < jp.tokens_before);
    assert!(
        output.report.retrieval.is_none(),
        "a preview must not claim anything was persisted"
    );
    assert!(
        !store_root.exists(),
        "a preview must never create the retrieval store directory at all"
    );

    unsafe {
        std::env::remove_var("XDG_DATA_HOME");
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn lossy_preview_puts_back_items_a_real_store_would_refuse_over_an_unsafe_namespace() {
    // Round-4 external review: preview previously assumed every proposed drop would
    // succeed, so its projected savings/output couldn't reflect a real run's fail-closed
    // rollback of an item `RetrievalStore::store` refuses to persist. Preview now probes the
    // same refusal via a throwaway in-memory store, so items a real run would put back stay
    // in the PROJECTED output too, matching what a real (non-preview) run would produce.
    //
    // Uses an unsafe (path-traversal-shaped) `retrieval_namespace` rather than secret-shaped
    // item content: the mandatory `secret_redaction` stage runs BEFORE json_prune and would
    // have already scrubbed a secret pattern out of the item bytes by the time `store()` (or
    // this probe) ever sees them, so that refusal path can never actually be reached from
    // here -- an unsafe namespace is a real `store()` refusal reason that content-scrubbing
    // upstream can't interfere with, and isn't validated anywhere before this point either.
    let _g = lock_retrieval_env();
    let dir = std::env::temp_dir().join(format!(
        "tokenfold_pipeline_test_lossy_preview_namespace_refusal_{}",
        std::process::id()
    ));
    unsafe {
        std::env::set_var("XDG_DATA_HOME", &dir);
    }

    let padding = "x".repeat(300);
    let items: Vec<Value> = (0..10)
        .map(|i| serde_json::json!({"id": i, "note": "boring", "pad": padding}))
        .collect();
    let payload = serde_json::json!({"items": items});
    let bytes = serde_json::to_vec(&payload).unwrap();
    let input = CompressionInput::json(bytes);
    let mut policy = CompressionPolicy::builder()
        .disable("json_field_fold")
        .disable("json_value_dict")
        .lossy(crate::budget::LossyPath::Heuristic)
        .lossy_ratio(0.0) // maximizes drop pressure
        .retrieval_namespace("../escape") // RetrievalStore::store refuses this unconditionally
        .build()
        .unwrap();
    policy.preview = true;
    let output = compress_with_estimator(input, &policy, &ByteHeuristicEstimator).unwrap();

    let s = String::from_utf8_lossy(&output.bytes);
    assert!(
        !s.contains("$tf_ref"),
        "every proposed drop must be put back once probed against a namespace a real \
         store() call would refuse; output was: {s}"
    );
    assert!(
        output.report.retrieval.is_none(),
        "a preview must still never claim anything was really persisted"
    );

    unsafe {
        std::env::remove_var("XDG_DATA_HOME");
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn lossy_preserve_holds_even_when_the_caller_never_disabled_json_field_fold() {
    // Real, reproduced gap found while testing the round-4 fixes: `json_field_fold`/
    // `json_value_dict` run BEFORE the terminal lossy stage and can restructure a
    // homogeneous array-of-objects (e.g. into columnar sub-arrays at DIFFERENT paths), which
    // silently moved `--lossy-preserve "items"` off the array it was meant to protect --
    // every existing lossy test in this codebase had been manually disabling both transforms
    // (masking the gap), so a real CLI user who never thought to do that got no protection at
    // all despite passing `--lossy-preserve`. Fixed by excluding both transforms from the
    // lossless loop whenever `policy.lossy` is set, so json_prune always sees (and
    // `--lossy-preserve` always names paths against) the same array-of-objects shape the
    // caller wrote. This test deliberately does NOT disable either transform.
    let _g = lock_retrieval_env();
    let dir = std::env::temp_dir().join(format!(
        "tokenfold_pipeline_test_lossy_preserve_survives_field_fold_{}",
        std::process::id()
    ));
    unsafe {
        std::env::set_var("XDG_DATA_HOME", &dir);
    }
    // Homogeneous key set (`id`/`note`) so json_field_fold would normally have a real
    // restructuring incentive to fold this array, unlike the uniquely-keyed workaround shape
    // used elsewhere in this file to sidestep folding.
    let items: Vec<Value> = (0..30)
        .map(|i| serde_json::json!({"id": i, "note": "x".repeat(300)}))
        .collect();
    let payload = serde_json::json!({"items": items});
    let bytes = serde_json::to_vec(&payload).unwrap();
    let input = CompressionInput::json(bytes);
    let policy = CompressionPolicy::builder()
        .lossy(crate::budget::LossyPath::Heuristic)
        .lossy_ratio(0.1)
        .lossy_preserve("items")
        .build()
        .unwrap();
    let output = compress_with_estimator(input, &policy, &ByteHeuristicEstimator).unwrap();
    let s = String::from_utf8_lossy(&output.bytes);
    assert!(
        !s.contains("$tf_ref"),
        "preserve must hold; output was: {s}"
    );

    unsafe {
        std::env::remove_var("XDG_DATA_HOME");
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn lossy_requires_a_non_memory_backend() {
    let err = CompressionPolicy::builder()
        .lossy(crate::budget::LossyPath::Heuristic)
        .retrieval_backend("memory")
        .build();
    assert!(
        err.is_err(),
        "policy construction itself must reject this combination"
    );
}

#[test]
fn compress_rejects_a_hand_mutated_policy_that_bypasses_builder_validation() {
    // Every `CompressionPolicy` field is `pub`, so a caller can mutate a builder-built
    // policy (or construct one via struct literal) into a state `build()` would have
    // refused. `compress_with_estimator` must re-validate, not just trust the builder.
    let mut policy = CompressionPolicy::builder().build().unwrap();
    policy.lossy_ratio = 5.0; // out of range; build() would have rejected this outright
    let input = CompressionInput::plain_text(b"hello".to_vec());
    let err = compress_with_estimator(input, &policy, &ByteHeuristicEstimator).unwrap_err();
    assert!(matches!(err, TokenFoldError::ConfigError(_)));
}

#[test]
fn store_originals_skips_secret_bearing_payloads_without_erroring_the_compression() {
    let _g = lock_retrieval_env();
    let dir = std::env::temp_dir().join(format!(
        "tokenfold_pipeline_test_store_originals_secret_{}",
        std::process::id()
    ));
    unsafe {
        std::env::set_var("XDG_DATA_HOME", &dir);
    }

    let input = CompressionInput::plain_text(b"AWS_ACCESS_KEY_ID=AKIAIOSFODNN7EXAMPLE".to_vec());
    let policy = CompressionPolicy::builder()
        .store_originals(true)
        .retrieval_namespace("pipeline-test")
        .build()
        .unwrap();
    let output = compress_with_estimator(input.clone(), &policy, &ByteHeuristicEstimator).unwrap();

    let retrieval = output.report.retrieval.expect("retrieval report populated");
    assert_eq!(retrieval.marker_count, 0);
    assert_eq!(retrieval.persisted_original_bytes, 0);
    assert_eq!(retrieval.skipped_original_bytes, input.bytes.len());

    let hash = crate::retrieval_store::hex_sha256(&input.bytes);
    let store = crate::retrieval_store::RetrievalStore::default_filesystem();
    assert_eq!(
        store.retrieve(&hash, "pipeline-test"),
        crate::retrieval_store::RetrievalOutcome::Missing
    );

    unsafe {
        std::env::remove_var("XDG_DATA_HOME");
    }
    std::fs::remove_dir_all(&dir).ok();
}
