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
