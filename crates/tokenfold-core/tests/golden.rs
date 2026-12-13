//! Cross-platform byte-exact golden tests: the same named input must produce byte-identical
//! output on every CI target, so any silent change in transform output shows up as a diff
//! and has to be justified alongside a version bump. Fixtures live at
//! the repo root under `tests/golden/{transform_id}/` so CLI/proxy/Python surfaces can share
//! them later; this file is the Rust runner against `tokenfold-core`'s transform functions.

use std::fs;
use std::path::PathBuf;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokenfold_core::modes::ALL_ENTRIES;
use tokenfold_core::transforms::{diff, json, logs, schema};

fn fixture(relative: &str) -> Vec<u8> {
    let path: PathBuf = [env!("CARGO_MANIFEST_DIR"), "..", "..", relative]
        .iter()
        .collect();
    fs::read(&path).unwrap_or_else(|e| panic!("failed to read fixture {}: {e}", path.display()))
}

#[test]
fn golden_json_minify_simple_object() {
    let input = fixture("tests/golden/json_minify/simple_object.in.json");
    let expected = fixture("tests/golden/json_minify/simple_object.out.json");
    let actual = json::minify_json(&input).expect("valid json fixture");
    assert_eq!(actual, expected);
}

#[test]
fn golden_json_minify_nested_array() {
    let input = fixture("tests/golden/json_minify/nested_array.in.json");
    let expected = fixture("tests/golden/json_minify/nested_array.out.json");
    let actual = json::minify_json(&input).expect("valid json fixture");
    assert_eq!(actual, expected);
}

#[test]
fn golden_json_minify_string_escapes() {
    let input = fixture("tests/golden/json_minify/string_escapes.in.json");
    let expected = fixture("tests/golden/json_minify/string_escapes.out.json");
    let actual = json::minify_json(&input).expect("valid json fixture");
    assert_eq!(actual, expected);
}

#[test]
fn golden_log_compaction_adjacent_duplicates() {
    let input = fixture("tests/golden/log_compaction/adjacent_duplicates.in.txt");
    let expected = fixture("tests/golden/log_compaction/adjacent_duplicates.out.txt");
    let input_text = String::from_utf8(input).expect("utf8 fixture");
    let actual = logs::compact(&input_text, false);
    assert_eq!(actual.into_bytes(), expected);
}

#[test]
fn golden_log_compaction_no_duplicates() {
    let input = fixture("tests/golden/log_compaction/no_duplicates.in.txt");
    let expected = fixture("tests/golden/log_compaction/no_duplicates.out.txt");
    let input_text = String::from_utf8(input).expect("utf8 fixture");
    let actual = logs::compact(&input_text, false);
    assert_eq!(actual.into_bytes(), expected);
}

#[test]
fn golden_schema_compaction_openai_tool_schema() {
    let input = fixture("tests/golden/schema_compaction/openai_tool_schema.in.json");
    let expected = fixture("tests/golden/schema_compaction/openai_tool_schema.out.json");
    let actual = schema::compact_schema(&input, 1).expect("valid json fixture");
    assert_eq!(actual, expected);
}

#[test]
fn golden_diff_compaction_small_diff() {
    let input = fixture("tests/golden/diff_compaction/small_diff.in.txt");
    let expected = fixture("tests/golden/diff_compaction/small_diff.out.txt");
    let input_text = String::from_utf8(input).expect("utf8 fixture");
    let actual = diff::compact_diff(&input_text, true);
    assert_eq!(actual.into_bytes(), expected);
}

#[test]
fn diff_compaction_replays_historical_loss_inputs_without_claiming_promotion() {
    // 009–010 have inconsistent line counts; 011–012 omit the file pair.
    // 013–016 are JSON and prose. These are refusal tests, not quality wins.
    for id in 9..=16 {
        let file = format!("eval/tasks/full_lossy/flp_{id:03}.json");
        let case: serde_json::Value = serde_json::from_slice(&fixture(&file)).unwrap();
        assert_eq!(case["transform_id"], "diff_compaction");
        let original = case["original"].as_str().unwrap();
        let keep = case["task_scope"] != "change_summary";
        assert_eq!(diff::compact_diff(original, keep), original, "{file}");
    }
}

#[test]
fn golden_preset_defaults_have_verified_lossless_fixtures() {
    use tokenfold_core::Preset::{Aggressive, Balanced, Conservative};
    use tokenfold_core::transforms::{json_dict, json_fold, log_fold};

    #[derive(Deserialize)]
    struct Manifest {
        golden: Vec<Golden>,
    }

    #[derive(Deserialize)]
    struct Golden {
        transform_id: String,
        version: String,
        input: String,
        expected: String,
        sha256: String,
        #[serde(default)]
        critical_tokens: Vec<String>,
    }

    let manifest = fixture("tests/golden/MANIFEST.toml");
    let manifest: Manifest = toml::from_str(std::str::from_utf8(&manifest).unwrap()).unwrap();
    for entry in ALL_ENTRIES.iter().filter(|entry| {
        [Conservative, Balanced, Aggressive]
            .into_iter()
            .any(|preset| entry.enabled_for(preset))
    }) {
        let id = entry.transform_id.as_str();
        let cases: Vec<_> = manifest
            .golden
            .iter()
            .filter(|case| case.transform_id == id && case.version == entry.version)
            .collect();
        assert!(
            !cases.is_empty(),
            "preset default {id}@{} has no committed golden fixture",
            entry.version
        );
        for case in cases {
            let input = fixture(&case.input);
            let expected = fixture(&case.expected);
            let encoded = match id {
                "json_minify" => json::minify_json(&input).unwrap(),
                "json_field_fold" => json_fold::fold_json(&input).unwrap(),
                "json_value_dict" => json_dict::dict_json(&input).unwrap(),
                "log_field_fold" => {
                    log_fold::fold_log(std::str::from_utf8(&input).unwrap()).into_bytes()
                }
                _ => panic!(
                    "{id}: add its encoder and lossless evidence before enabling it by default"
                ),
            };
            assert!(
                encoded.len() < input.len(),
                "{id}: {} did not exercise savings",
                case.input
            );
            // A successful decode alone does not prove the model saw the critical literals.
            assert!(
                !case.critical_tokens.is_empty(),
                "{id}: no critical tokens for {}",
                case.input
            );
            let source = std::str::from_utf8(&input).unwrap();
            let visible = std::str::from_utf8(&encoded).unwrap();
            for (i, token) in case.critical_tokens.iter().enumerate() {
                assert!(
                    !token.trim().is_empty()
                        && !case.critical_tokens[..i].contains(token)
                        && source.contains(token),
                    "{id}: invalid critical token {token:?} for {}",
                    case.input
                );
                assert!(
                    visible.contains(token),
                    "{id}: lost critical token {token:?} from {}",
                    case.input
                );
            }
            assert_eq!(encoded, expected, "{id}: {}", case.input);
            assert_eq!(
                format!("{:x}", Sha256::digest(&encoded)),
                case.sha256,
                "{id}: wrong golden hash"
            );
            if id == "log_field_fold" {
                assert_eq!(
                    log_fold::unfold_log(std::str::from_utf8(&encoded).unwrap()).into_bytes(),
                    input
                );
                continue;
            }
            let decoded = match id {
                "json_field_fold" => json_fold::unfold_json(&encoded).unwrap(),
                "json_value_dict" => json_dict::undict_json(&encoded).unwrap(),
                _ => encoded.clone(),
            };
            if id != "json_minify" {
                assert!(decoded != encoded, "{id}: no structural frame was emitted");
            }
            let ordered_json = |bytes: &[u8]| {
                let value: serde_json::Value = serde_json::from_slice(bytes).unwrap();
                serde_json::to_vec(&value).unwrap()
            };
            assert_eq!(
                ordered_json(&decoded),
                ordered_json(&input),
                "{id}: changed ordered JSON"
            );
        }
    }
}
