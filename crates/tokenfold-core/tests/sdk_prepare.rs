use tokenfold_core::sdk::prepare_json;

fn run(wire: &str) -> serde_json::Value {
    serde_json::from_str(&prepare_json(wire).unwrap()).unwrap()
}

#[test]
fn prepare_golden_decisions_use_the_same_receipts_as_direct_core() {
    use tokenfold_core::{
        CompressionInput, CompressionPolicy, Fidelity, InputFormat, Representation,
    };
    let fixtures: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/sdk-prepare/lossless.json"
    ))
    .unwrap();
    for fixture in fixtures {
        let call = &fixture["call"];
        let wire = call.to_string();
        let actual = run(&wire);
        for (key, expected) in fixture["expected"].as_object().unwrap() {
            assert_eq!(&actual[key], expected, "{}: {key}", fixture["name"]);
        }
        let text = call["input"]["text"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| call["input"]["value"].to_string());
        let format = if call["options"]["format"] == "text" {
            InputFormat::PlainText
        } else {
            InputFormat::Json
        };
        let representation = if call["options"]["representation"] == "folded" {
            Representation::Folded
        } else {
            Representation::Json
        };
        let policy = CompressionPolicy::builder()
            .fidelity(Fidelity::Lossless)
            .representation(representation)
            .build()
            .unwrap();
        let direct = tokenfold_core::compress(
            CompressionInput {
                format,
                bytes: text.into_bytes(),
            },
            &policy,
        )
        .unwrap();
        assert_eq!(
            actual["receipt"],
            serde_json::to_value(direct.report).unwrap(),
            "{}",
            fixture["name"]
        );
        assert_eq!(run(&wire), actual);
    }
}

#[test]
fn prepare_mode_fixtures_keep_baseline_accounting() {
    let fixtures: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/sdk-prepare/modes.json"
    ))
    .unwrap();
    for fixture in fixtures {
        let actual = run(&fixture["call"].to_string());
        for (key, expected) in fixture["expected"].as_object().unwrap() {
            assert_eq!(&actual[key], expected, "{}: {key}", fixture["name"]);
        }
        let receipt = &actual["receipt"];
        assert_eq!(receipt["mode"], actual["mode"]);
        assert_eq!(receipt["would_save"], actual["would_save"]);
        assert_eq!(receipt["original_tokens"], receipt["compressed_tokens"]);
        assert_eq!(receipt["saved_tokens"], 0);
        assert!(receipt["feature_digest"].is_string());
        assert!(receipt["retrieval"].is_null());
    }
}

#[test]
fn prepared_json_is_data_and_uses_the_native_receipt() {
    let wire = r#"{"input":{"kind":"text","text":"{ \"messages\": [{\"role\":\"business\"}], \"items\":[100000000000000001,100000000000000002] }"}}"#;
    let expected =
        r#"{"messages":[{"role":"business"}],"items":[100000000000000001,100000000000000002]}"#;
    let reply = run(wire);
    assert_eq!(reply["output"], expected);
    assert_eq!(reply["kind"], "json");
    assert_eq!(reply["changed"], true);
    assert_eq!(reply["receipt"]["schema_version"], "2.2");
    assert_eq!(reply["receipt"]["format"], "json");
    assert_eq!(
        reply["receipt"]["feature_digest"].as_str().unwrap().len(),
        64
    );
    assert_eq!(run(wire), reply);
    let replay = run(&serde_json::json!({"input":{"kind":"text","text":expected}}).to_string());
    assert_eq!(replay["output"], expected);
    assert_eq!(replay["changed"], false);
}

#[test]
fn strict_options_and_hard_target_fail_without_receipt_payload_leaks() {
    let wrong = run(
        r#"{"input":{"kind":"text","text":"private-source"},"options":{"typo":"private-option"}}"#,
    );
    assert_eq!(wrong["error"]["code"], "bad_option");
    assert!(!wrong.to_string().contains("private-"));
    let null_format =
        run(r#"{"input":{"kind":"text","text":"private-source"},"options":{"format":null}}"#);
    assert_eq!(null_format["error"]["code"], "bad_option");
    let huge = run(r#"{"input":{"kind":"json","value":{"id":9007199254740992}}}"#);
    assert_eq!(huge["error"]["code"], "not_json");
    let unmet = run(
        r#"{"input":{"kind":"text","text":"private-source"},"options":{"target_tokens":0,"require_target":true}}"#,
    );
    assert!(matches!(
        unmet["error"]["code"].as_str(),
        Some("unmet" | "unknown")
    ));
    assert!(unmet["error"]["receipt"]["feature_digest"].is_string());
    assert!(unmet.get("output").is_none());
    assert!(!unmet.to_string().contains("private-source"));
}

#[test]
fn observe_projects_savings_without_releasing_projected_bytes_or_claiming_actual_savings() {
    let raw = "{ \"items\" : [ 1, 2, 3, 4 ] }";
    let call = |options: serde_json::Value| {
        run(&serde_json::json!({"input":{"kind":"text","text":raw},"options":options}).to_string())
    };
    let optimized = call(serde_json::json!({}));
    let saved = optimized["saved"].as_u64().unwrap();
    assert!(saved > 0);
    let projected_target = optimized["tokens_after"].as_u64().unwrap();
    assert_eq!(
        call(serde_json::json!({"target_tokens":projected_target,"require_target":true}))["budget_status"],
        "met"
    );
    let observe = call(serde_json::json!({"mode":"observe","target_tokens":projected_target}));
    assert_eq!(observe["output"], raw);
    assert_eq!(observe["changed"], false);
    assert_eq!(observe["saved"], 0);
    assert_eq!(observe["would_save"], saved);
    assert_eq!(observe["tokens_before"], observe["tokens_after"]);
    assert_eq!(observe["budget_status"], "unmet");
    let receipt = &observe["receipt"];
    assert_eq!(receipt["mode"], "observe");
    assert_eq!(receipt["would_save"], saved);
    assert_eq!(receipt["saved_tokens"], 0);
    assert_eq!(receipt["original_tokens"], receipt["compressed_tokens"]);
    assert_eq!(receipt["transforms"], serde_json::json!([]));
    assert!(receipt["retrieval"].is_null());
    let hard = call(
        serde_json::json!({"mode":"observe","target_tokens":projected_target,"require_target":true}),
    );
    assert_eq!(hard["error"]["code"], "unmet");
    assert_eq!(hard["error"]["receipt"]["mode"], "observe");
    assert!(hard.get("output").is_none());
    let expired = call(serde_json::json!({"mode":"observe","policy":{"deadline_ms":0}}));
    assert_eq!(expired["output"], raw);
    assert_eq!(expired["reason"], "deadline");
    assert!(expired["would_save"].is_null());
}

#[test]
fn passthrough_never_optimizes_or_relaxes_a_required_target() {
    let raw = "{ \"secret\": \"sk-TESTONLY0123456789abcdefghijkl\" }";
    let call = |options: serde_json::Value| {
        run(&serde_json::json!({"input":{"kind":"text","text":raw},"options":options}).to_string())
    };
    let reply = call(serde_json::json!({"mode":"passthrough","format":"json"}));
    assert_eq!(reply["output"], raw);
    assert_eq!(reply["reason"], "passthrough");
    assert_eq!(reply["receipt"]["mode"], "passthrough");
    assert_eq!(reply["receipt"]["saved_tokens"], 0);
    assert!(reply["would_save"].is_null());
    assert!(!reply["receipt"].to_string().contains("TESTONLY"));
    let hard =
        call(serde_json::json!({"mode":"passthrough","target_tokens":0,"require_target":true}));
    assert_eq!(hard["error"]["code"], "unmet");
    assert!(hard.get("output").is_none());
    assert!(!hard.to_string().contains("TESTONLY"));
}

#[test]
fn sdk_off_switch_uses_passthrough_without_a_projection() {
    const CHILD: &str = "TOKENFOLD_TEST_SDK_OFF_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "sdk_off_switch_uses_passthrough_without_a_projection",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .env("TOKENFOLD_SDK_OFF", "1")
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
        return;
    }
    let raw = "{ \"items\" : [ 1, 2 ] }";
    for mode in ["optimize", "observe", "passthrough"] {
        let wire = serde_json::json!({"input":{"kind":"text","text":raw},"options":{"mode":mode}});
        let reply = run(&wire.to_string());
        assert_eq!(reply["output"], raw);
        assert_eq!(reply["mode"], "passthrough");
        assert_eq!(reply["reason"], "env_off");
        assert_eq!(reply["receipt"]["bypass"]["reason"], "env_off");
        assert!(reply["would_save"].is_null());
    }
    let hard = run(
        r#"{"input":{"kind":"text","text":"private"},"options":{"target_tokens":0,"require_target":true}}"#,
    );
    assert_eq!(hard["error"]["code"], "unmet");
    assert!(hard.get("output").is_none());
}
