use std::collections::{BTreeMap, HashSet};

use serde::Deserialize;
use tokenfold_core::budget::TaskScope;
use tokenfold_core::report::{SkippedReason, TransformStatus};
use tokenfold_core::router::{detect, detect_format};
use tokenfold_core::token_estimator::ByteHeuristicEstimator;
use tokenfold_core::{
    CompressionInput, CompressionPolicy, InputFormat, Preset, compress_with_estimator,
};

const CLASSES: [&str; 12] = [
    "binary",
    "build_log",
    "code",
    "config",
    "diff",
    "git_status",
    "html",
    "json",
    "json_messages",
    "prose",
    "search",
    "table",
];

#[derive(Deserialize)]
#[serde(untagged)]
enum Payload {
    Text(String),
    Bytes(Vec<u8>),
}

impl Payload {
    fn bytes(&self) -> &[u8] {
        match self {
            Self::Text(text) => text.as_bytes(),
            Self::Bytes(bytes) => bytes,
        }
    }
}

fn corpus() -> impl Iterator<Item = (&'static str, &'static str, Payload)> {
    include_str!("fixtures/detector-corpus.jsonl")
        .lines()
        .map(|line| serde_json::from_str(line).expect("valid detector fixture"))
}

#[test]
fn labelled_corpus_has_at_least_95_percent_accuracy() {
    let mut names = HashSet::new();
    let mut inputs = HashSet::new();
    let mut scores: BTreeMap<&str, (usize, usize)> =
        CLASSES.into_iter().map(|class| (class, (0, 0))).collect();
    let mut misses = Vec::new();
    for (expected, name, payload) in corpus() {
        assert!(names.insert(name), "duplicate sample name {name}");
        assert!(
            inputs.insert(payload.bytes().to_vec()),
            "duplicate payload {name}"
        );
        let actual = detect(payload.bytes()).to_string();
        if name == "fenced-patch" {
            assert_eq!(detect_format(payload.bytes()), InputFormat::GitDiff);
        }
        let top_level = |label: &str| label.starts_with("code:");
        let class = if top_level(expected) {
            "code"
        } else {
            expected
        };
        let (correct, total) = scores.get_mut(class).expect("known top-level class");
        *total += 1;
        if actual == expected || (expected == "code" && top_level(&actual)) {
            *correct += 1;
        } else {
            misses.push(format!("{name}: expected {expected}, got {actual}"));
        }
    }
    let mut correct = 0;
    let mut total = 0;
    for (kind, (hits, samples)) in scores {
        assert!(samples >= 30, "too few {kind} samples: {samples}");
        eprintln!("{kind:14} {hits}/{samples}");
        correct += hits;
        total += samples;
    }
    if !misses.is_empty() {
        eprintln!("{}", misses.join("\n"));
    }
    assert!(correct * 100 >= total * 95, "{correct}/{total} (<95%)");
    eprintln!("Detector accuracy: {correct}/{total}");
}

#[test]
fn porcelain_v2_stash_counts_need_corroborating_status_lines() {
    for name in ["porcelain-v2-changed", "porcelain-v2-stash-no-branch"] {
        let (_, _, Payload::Text(status)) = corpus().find(|(_, key, _)| *key == name).unwrap()
        else {
            panic!("fixture must be text");
        };
        assert_eq!(
            detect(status.as_bytes()).to_string(),
            "git_status",
            "{name}"
        );
        let bad_count = status.replace("# stash 2", "# stash +2");
        assert_ne!(
            detect(bad_count.as_bytes()).to_string(),
            "git_status",
            "{name}"
        );
    }
    assert_ne!(detect(b"# stash 2\n").to_string(), "git_status");
    assert_ne!(
        detect(b"# stash 2\n\nNotes about work.\n").to_string(),
        "git_status"
    );
    assert_ne!(
        detect(b"# stash 2\n\n? How do I recover this stash?\n").to_string(),
        "git_status"
    );
}

#[test]
fn labelled_code_and_git_status_never_enter_the_lossy_text_compressor() {
    let policy = CompressionPolicy::builder()
        .preset(Preset::Aggressive)
        .task_scope(TaskScope::ChangeSummary)
        .experimental(true)
        .enable("log_compaction")
        .enable("diff_compaction")
        .build()
        .unwrap();
    let compress =
        |input| compress_with_estimator(input, &policy, &ByteHeuristicEstimator).unwrap();
    assert!(
        compress(CompressionInput::command_output(
            b"INFO job ready\nINFO job ready\n"
        ))
        .report
        .transforms
        .iter()
        .any(|step| step.id == "log_compaction"),
        "the test policy must actually select log compression"
    );
    assert!(
        compress(CompressionInput::git_diff(
            b"--- a\n+++ b\n@@ -1 +1 @@\n-old\n+new\n"
        ))
        .report
        .transforms
        .iter()
        .any(|step| step.id == "diff_compaction"),
        "the test policy must actually select diff compression"
    );
    for (label, name, payload) in corpus() {
        if label != "git_status" && !label.starts_with("code:") {
            continue;
        }
        for input in [
            CompressionInput::command_output(payload.bytes()),
            CompressionInput::git_diff(payload.bytes()),
        ] {
            let output = compress(input);
            let mut lossy_entries =
                output.report.transforms.iter().filter(|step| {
                    matches!(step.id.as_str(), "log_compaction" | "diff_compaction")
                });
            if label == "git_status" {
                assert!(
                    lossy_entries.next().is_none(),
                    "lossy compressor selected for {name}"
                );
                assert_eq!(output.bytes, payload.bytes(), "git status changed: {name}");
            } else {
                let first = lossy_entries
                    .next()
                    .expect("code must explain the skipped compressor");
                for step in std::iter::once(first).chain(lossy_entries) {
                    assert_eq!(step.status, TransformStatus::Skipped, "{name}");
                    assert_eq!(
                        step.skipped_reason,
                        Some(SkippedReason::NotApplicableToFormat),
                        "{name}"
                    );
                }
            }
        }
    }
}
