use serde_json::Value;

pub fn format(call: &Value) -> &'static str {
    match call["protocol"].as_str().unwrap() {
        "openai_chat" | "openai_responses" => "openai_json",
        "anthropic_messages" => "anthropic_json",
        other => panic!("unexpected fixture protocol: {other}"),
    }
}

pub fn assert_receipt(actual: &Value, oracle: &Value, label: &str) {
    // The local surfaces keep their mandatory-mask stage and transport names.
    for key in [
        "schema_version",
        "format",
        "fidelity",
        "status",
        "original_tokens",
        "compressed_tokens",
        "saved_tokens",
        "estimator",
        "feature_digest",
        "reverted_units",
    ] {
        assert_eq!(actual[key], oracle[key], "{label}: {key}");
    }
    let canonical_units = |report: &Value| {
        let mut units = report["units"].as_array().unwrap().clone();
        for unit in &mut units {
            let unit = unit.as_object_mut().unwrap();
            unit.remove("route");
            unit.remove("elapsed_micros");
        }
        units
    };
    assert_eq!(
        canonical_units(actual),
        canonical_units(oracle),
        "{label}: units"
    );
}
