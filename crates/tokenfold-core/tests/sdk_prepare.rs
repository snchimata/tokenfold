use tokenfold_core::sdk::prepare_json;

#[test]
fn raw_sdk_out_of_range_integers_are_left_byte_exact() {
    use serde_json::{Value, json};

    let prepare = |text: &str, format: &str, representation: &str| -> Value {
        let call = json!({"input":{"kind":"text","text":text},"options":{"format":format,"representation":representation}});
        serde_json::from_str(&prepare_json(&call.to_string()).unwrap()).unwrap()
    };
    let oversized = "9".repeat(400);
    for digits in ["18446744073709551616", "-9223372036854775809", &oversized] {
        let text = format!("{{ \"value\": {digits}, \"kept\": [ 1, 2 ] }}");
        for representation in ["json", "folded"] {
            let result = prepare(&text, "json", representation);
            assert_eq!(result["output"], text);
            assert_eq!(result["changed"], false);
            assert_eq!(result["reason"], "unsafe_number");
        }
        assert_eq!(prepare(&text, "auto", "json")["reason"], "unsafe_number");
    }
    let text = r#"{ "bounds": [18446744073709551615, -9223372036854775808], "decimals": [18446744073709551616.0, 18446744073709551616e-1], "text": "say \"18446744073709551616\"" }"#;
    assert_eq!(prepare(text, "json", "json")["changed"], true);
    let invalid = prepare("{\"value\":18446744073709551616,]", "json", "json");
    assert_eq!(invalid["error"]["code"], "not_json");
    assert!(invalid.get("output").is_none());
    let hard = json!({"input":{"kind":"text","text":"{ \"value\": 18446744073709551616 }"},
        "options":{"target_tokens":1,"require_target":true}});
    let hard: Value = serde_json::from_str(&prepare_json(&hard.to_string()).unwrap()).unwrap();
    assert_eq!(hard["error"]["code"], "unmet");
    assert!(hard.get("output").is_none());
}

#[test]
fn raw_sdk_number_guard_does_not_bypass_mandatory_redaction() {
    use serde_json::{Value, json};

    let secret = format!("ghp_{}", "A".repeat(36));
    let text = format!("{{ \"overflow\": 18446744073709551616, \"credential\": \"{secret}\" }}");
    let call = json!({"input":{"kind":"text","text":text},"options":{"representation":"json"}});
    let decision: Value = serde_json::from_str(&prepare_json(&call.to_string()).unwrap()).unwrap();
    let output = decision["output"]
        .as_str()
        .expect("must return a checked baseline");
    assert!(!output.contains(&secret));
    assert!(output.starts_with("{ \"overflow\": 18446744073709551616, \"credential\": \""));
    assert!(output.ends_with("\" }"));
    assert_eq!(decision["reason"], "unsafe_number");
    let refusing = call
        .to_string()
        .replace("18446744073709551616", &"9".repeat(400));
    let refused: Value = serde_json::from_str(&prepare_json(&refusing).unwrap()).unwrap();
    assert_eq!(refused["error"]["code"], "not_json");
    assert!(refused.get("output").is_none());
}

#[test]
fn private_restore_wire_fixtures() {
    let fixtures: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/sdk-prepare/restore.json"
    ))
    .unwrap();
    for fixture in fixtures {
        let output = tokenfold_core::sdk::restore_json(&fixture["call"].to_string()).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&output).unwrap(),
            fixture["expected"],
            "{}",
            fixture["name"]
        );
    }
}

#[test]
fn private_restore_query_filters_only_a_complete_authorized_original() {
    use serde_json::json;
    use tokenfold_core::retrieval_store::RetrievalStore;

    let root = std::env::temp_dir().join(format!("tokenfold-sdk-query-{}", std::process::id()));
    let store = RetrievalStore::filesystem(root.join("retrieve"));
    let original = "  Résumé parser failed at EOF.\r\nKeep this exact tail.\r\n";
    let entry = store.store(original.as_bytes(), "sdk", None).unwrap();
    let expired = store.store(b"expired parser", "sdk", Some(0)).unwrap();
    let lookup = |text: &str, query: serde_json::Value| {
        restore_wire(json!({"text":text,
        "query":query,"store":{"namespace":"sdk","data_dir":root}}))
    };
    let matches = lookup(&entry.hash, json!("RÉSUMÉ"));
    let missing = lookup(&entry.hash, json!("parse")); // whole words, not substrings
    let empty = lookup(&entry.hash, json!("---"));
    let stale = lookup(&expired.hash, json!("parser"));
    let foreign = json!({"hash":entry.hash,"alg":"sha256","namespace":"other"}).to_string();
    let denied = lookup(&foreign, json!("parser"));
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(matches, json!({"output":original}));
    for (response, code) in [
        (missing, "not_found"),
        (empty, "bad_option"),
        (stale, "expired"),
        (denied, "namespace_denied"),
    ] {
        assert_eq!(response["error"]["code"], code);
        assert!(response.get("output").is_none());
    }
}

#[test]
fn restore_client_counts_only_terminal_store_results_once_and_is_isolated() {
    use serde_json::{Value, json};
    use tokenfold_core::retrieval_store::RetrievalStore;
    use tokenfold_core::sdk::RestoreClient;

    let root = std::env::temp_dir().join(format!(
        "tokenfold-sdk-retrieval-activity-{}",
        std::process::id()
    ));
    let store = RetrievalStore::filesystem(root.join("retrieve"));
    let live = store
        .store(br#"{"row":"parser original"}"#, "sdk", None)
        .unwrap();
    let expired = store.store(b"expired original", "sdk", Some(0)).unwrap();
    let a = RestoreClient::default();
    let b = RestoreClient::default();
    let attempt = |text: String, query: Option<&str>| {
        let wire = json!({"text":text,"query":query,"store":{"namespace":"sdk","data_dir":root}});
        serde_json::from_str::<Value>(&a.restore_json(&wire.to_string()).unwrap()).unwrap()
    };
    let snapshot = |client: &RestoreClient| {
        serde_json::from_str::<Value>(&client.stats_json().unwrap()).unwrap()
    };
    let marker = json!({"$tf_ref":{"hash":live.hash,"alg":"sha256","namespace":"sdk"}});
    assert_eq!(
        attempt(json!([marker, marker]).to_string(), Some("parser"))["output"],
        r#"[{"row":"parser original"},{"row":"parser original"}]"#
    );
    assert_eq!(
        attempt(live.hash.clone(), Some("unknown"))["error"]["code"],
        "not_found"
    );
    assert_eq!(attempt("0".repeat(64), None)["error"]["code"], "not_found");
    assert_eq!(attempt(expired.hash, None)["error"]["code"], "expired");
    assert_eq!(
        attempt("plain parser".into(), Some("parser"))["output"],
        "plain parser"
    );
    assert_eq!(
        attempt(
            json!({"hash":live.hash,"alg":"sha256","namespace":"other"}).to_string(),
            None
        )["error"]["code"],
        "namespace_denied"
    );
    assert_eq!(
        attempt(live.hash, Some("----"))["error"]["code"],
        "bad_option"
    );
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(
        snapshot(&a),
        json!({"retrieval":{"hit":1,"miss":2,"expired":1}})
    );
    assert_eq!(
        snapshot(&b),
        json!({"retrieval":{"hit":0,"miss":0,"expired":0}})
    );
}

#[test]
fn composed_client_honors_defaults_counts_only_its_work_and_closes() {
    use serde_json::{Value, json};
    use tokenfold_core::sdk::SdkClient;

    let make = || SdkClient::open(r#"{"defaults":{"mode":"observe","format":"json"}}"#).unwrap();
    let client = make();
    let other = make();
    let snapshot =
        |client: &SdkClient| serde_json::from_str::<Value>(&client.stats_json().unwrap()).unwrap();
    let original = "{ \"items\" : [ 1, 2, 3 ] }";
    let call = |opts| json!({"input":{"kind":"text","text":original},"options":opts}).to_string();
    let observe: Value =
        serde_json::from_str(&client.prepare_json(&call(json!({}))).unwrap()).unwrap();
    assert_eq!(observe["mode"], "observe");
    assert_eq!(observe["output"], original);
    assert!(observe["would_save"].as_u64().unwrap() > 0);
    let optimize: Value = serde_json::from_str(
        &client
            .prepare_json(&call(json!({"mode":"optimize"})))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(optimize["output"], r#"{"items":[1,2,3]}"#);
    let mut session = client
        .begin_prepare(&call(json!({"mode":"optimize"})), "test")
        .unwrap();
    session
        .step(r#"{"candidate_id":1,"counter_id":"test","tokens":10,"basis":"exact"}"#)
        .unwrap();
    session
        .step(r#"{"candidate_id":2,"counter_id":"test","tokens":6,"basis":"exact"}"#)
        .unwrap();
    assert!(session.finish().is_ok());
    assert!(session.finish().is_err());
    let measured = snapshot(&client);
    assert_eq!(measured["calls"], 3);
    assert_eq!(measured["changed"], 2);
    assert_eq!(measured["would_save"], observe["would_save"]);
    assert_eq!(measured["saved"], optimize["saved"].as_u64().unwrap() + 4);
    assert_eq!(snapshot(&other)["calls"], 0);
    client.close();
    client.close();
    let denied: Value =
        serde_json::from_str(&client.prepare_json(&call(json!({}))).unwrap()).unwrap();
    assert_eq!(denied["error"]["code"], "closed");
    let denied: Value =
        serde_json::from_str(&client.restore_json(r#"{"text":"untouched"}"#).unwrap()).unwrap();
    assert_eq!(denied["error"]["code"], "closed");
    assert_eq!(snapshot(&client), measured);
}

#[test]
fn composed_client_binds_restore_authority_to_the_constructor() {
    use serde_json::{Value, json};
    use tokenfold_core::retrieval_store::RetrievalStore;
    use tokenfold_core::sdk::SdkClient;

    let root =
        std::env::temp_dir().join(format!("tokenfold-sdk-client-bound-{}", std::process::id()));
    let hash = RetrievalStore::filesystem(root.join("retrieve"))
        .store(b"exact sdk original", "mine", None)
        .unwrap()
        .hash;
    let client =
        SdkClient::open(&json!({"store":true,"namespace":"mine","data_dir":root}).to_string())
            .unwrap();
    let restore = |call: Value| {
        serde_json::from_str::<Value>(&client.restore_json(&call.to_string()).unwrap()).unwrap()
    };
    let found = restore(json!({"text":hash}));
    let denied = restore(
        json!({"text":json!({"hash":hash,"namespace":"other","alg":"sha256"}).to_string()}),
    );
    let override_error = restore(json!({"text":hash,"store":null}));
    let original = reversible_fixture().to_string();
    let configured = SdkClient::open(
        &json!({
            "store":true,"namespace":"mine","data_dir":root,
            "defaults":{"fidelity":"reversible","policy":{"keep_ratio":0.4,"deadline_ms":0}}
        })
        .to_string(),
    )
    .unwrap();
    let prepared: Value = serde_json::from_str(&configured.prepare_json(&json!({
        "input":{"kind":"text","text":original},"options":{"policy":{"deadline_ms":null}}
    }).to_string()).unwrap()).unwrap();
    assert!(
        prepared["receipt"]["retrieval"]["marker_count"]
            .as_u64()
            .is_some_and(|count| count > 0),
        "reason={}; error={}; transforms={}",
        prepared["reason"],
        prepared["error"],
        prepared["receipt"]["transforms"]
    );
    let rebuilt: Value = serde_json::from_str(
        &configured
            .restore_json(&json!({"text":prepared["output"]}).to_string())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(rebuilt["output"], original);
    let stats: Value = serde_json::from_str(&client.stats_json().unwrap()).unwrap();
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(found["output"], "exact sdk original");
    assert_eq!(denied["error"]["code"], "namespace_denied");
    assert_eq!(override_error["error"]["code"], "bad_option");
    assert_eq!(stats["retrieval"], json!({"hit":1,"miss":0,"expired":0}));
    assert!(SdkClient::open(r#"{"defaults":{"fidelity":"reversible"}}"#).is_err());
    assert!(SdkClient::open(r#"{"defaults":{"mode":"observe","mode":"optimize"}}"#).is_err());
}

const RESTORE_LIMIT: usize = 8 * 1024 * 1024;

fn restore_wire(call: serde_json::Value) -> serde_json::Value {
    let reply = tokenfold_core::sdk::restore_json(&call.to_string()).unwrap();
    serde_json::from_str(&reply).unwrap()
}

fn assert_restore_too_large(reply: serde_json::Value) {
    assert!(
        reply.get("output").is_none(),
        "oversized restore returned output"
    );
    assert_eq!(
        reply,
        serde_json::json!({"error": {
            "code": "too_large",
            "class": "refused_error",
            "message": "restored output exceeds the byte limit",
            "retryable": false
        }})
    );
}

#[test]
fn private_restore_bounds_plain_utf8_in_bytes() {
    use serde_json::json;

    let text = "é".repeat(RESTORE_LIMIT / 2);
    assert_eq!(restore_wire(json!({"text": text}))["output"], text);
    assert_restore_too_large(restore_wire(
        json!({"text": text + "!", "query": "unmatched"}),
    ));
}

#[test]
fn folded_json_uses_key_set_buckets_and_restores_absent_null_and_row_order() {
    use serde_json::json;
    let common = "warehouse_manifest_long_primary_identifier";
    let status = "warehouse_manifest_optional_callback_status";
    let count = "warehouse_manifest_long_signed_inventory_total";
    let rows = (0..24)
        .map(|i| match i % 4 {
            0 => json!({(common): i, (status): null, (count): u64::MAX}),
            1 => json!({(count): i, (common): i}),
            2 => json!({(common): i, (status): {"absent": -1}, (count): u64::MAX}),
            _ => json!({(status): "present", (common): i, (count): -77}),
        })
        .collect::<Vec<_>>();
    let source = serde_json::to_string(&json!({"rows":rows})).unwrap();
    let mut call = json!({"input":{"kind":"text","text":source},
        "options":{"format":"json","fidelity":"lossless","representation":"folded"}});
    let decision = prepare_wire(&call);
    let output = decision["output"].as_str().unwrap();
    assert!(decision["changed"] == true && output.contains("__tf_shapes__"));
    let wire: serde_json::Value = serde_json::from_str(output).unwrap();
    assert_eq!(
        wire["rows"]["__tf_shapes__"],
        json!([[0, 1, 2], [1, -1, 0], [1, 0, 2]])
    );
    assert!(!output.contains("__tf_dict__"));
    assert_eq!(restore_wire(json!({"text":output}))["output"], source);
    call["options"]["policy"]["deadline_ms"] = json!(10_000);
    assert_eq!(prepare_wire(&call)["output"], output);
    call["options"]["representation"] = json!("json");
    assert_eq!(prepare_wire(&call)["output"], source);
    let mixed = format!("Results below:\r\n{source}\r\nEnd of report.");
    call["input"]["text"] = json!(mixed);
    call["options"]["format"] = json!("text");
    call["options"]["representation"] = json!("folded");
    call["options"]["compressors"] = json!(["mixed_sections"]);
    let decision = prepare_wire(&call);
    let output = decision["output"].as_str().unwrap();
    assert!(output.starts_with("__tf_mixed1__\n") && output.contains("__tf_shapes__"));
    assert_eq!(restore_wire(json!({"text":output}))["output"], mixed);
}

#[test]
fn scalar_array_fold_restores_nonadjacent_duplicates_and_mixed_types_exactly() {
    use serde_json::json;
    let label = "warehouse inventory callback completed with duplicate labels 東京, status pending reconciliation after the dispatch queue acknowledged the last manifest";
    let mut rows = Vec::new();
    for i in 0..32 {
        rows.extend([
            json!(label),
            json!(-0.0),
            json!(u64::MAX),
            json!(label),
            serde_json::Value::Null,
            json!(true),
            json!([i]),
            json!({"ordinal":i}),
        ]);
    }
    let source = json!({"records":rows}).to_string();
    let mut call = json!({"input":{"kind":"text","text":source},
        "options":{"format":"json","fidelity":"lossless","representation":"folded",
                   "compressors":["scalar_array_fold"]}});
    let reply = prepare_wire(&call);
    assert_eq!(reply["changed"], true, "{}", reply["report"]);
    let output = reply["output"].as_str().unwrap();
    let parsed: serde_json::Value = serde_json::from_str(output).unwrap();
    assert_eq!(
        parsed["records"]["__tf_scalar_groups__"]["string"],
        json!([[64, label]])
    );
    assert!(parsed["records"]["__tf_scalar_groups__"]["object"].is_array());
    assert!(!output.contains("__tf_dict__"));
    assert_eq!(restore_wire(json!({"text":output}))["output"], source);
    call["options"]["policy"]["deadline_ms"] = json!(10_000);
    assert_eq!(prepare_wire(&call)["output"], output);
    let noncanonical = source.replace("-0.0", "-0e+00");
    assert_ne!(source, noncanonical);
    call["input"]["text"] = json!(noncanonical);
    assert_eq!(prepare_wire(&call)["output"], noncanonical);
    call["input"]["text"] = json!(source);
    call["options"]["representation"] = json!("json");
    assert_eq!(prepare_wire(&call)["output"], source);
}

#[test]
fn scalar_array_codec_rejects_wrong_type_invalid_slot_and_wrong_count() {
    use tokenfold_core::{DecodeFormat, decode};
    for bytes in [
        br#"{"__tf_scalar_groups__":{"number":[[2,"x"]]},"__tf_scalar_order__":[[2,2]]}"#
            .as_slice(),
        br#"{"__tf_scalar_groups__":{"string":[[2,"x"]]},"__tf_scalar_order__":[[27,2]]}"#,
        br#"{"__tf_scalar_groups__":{"string":[[2,"x"]]},"__tf_scalar_order__":[[3,1]]}"#,
        br#"{"__tf_scalar_groups__":{"object":[[2,{"k":1}]]},"__tf_scalar_order__":[[5,2]]}"#,
        br#"{"__tf_scalar_groups__":{"string":[[4194305,"x"]]},"__tf_scalar_order__":[[3,4194305]]}"#,
    ] {
        assert!(
            decode(bytes, DecodeFormat::Json).is_err(),
            "{}",
            String::from_utf8_lossy(bytes)
        );
    }
}

#[test]
fn scalar_array_restore_rejects_duplicate_frame_keys_but_preserves_plain_json() {
    use serde_json::json;
    let duplicate = r#"{"__tf_scalar_groups__":{"string":[[2,"x"]],"string":[[2,"y"]]},"__tf_scalar_order__":[[3,2]]}"#;
    let plain = r#"{"key":1,"key":2}"#;
    assert!(
        tokenfold_core::decode(duplicate.as_bytes(), tokenfold_core::DecodeFormat::Json).is_err()
    );
    assert_eq!(
        restore_wire(json!({"text":duplicate}))["error"]["code"],
        "bad_option"
    );
    assert_eq!(restore_wire(json!({"text":plain}))["output"], plain);
}

#[test]
fn scalar_array_fold_keeps_the_original_shape_available_for_explicit_pruning() {
    use serde_json::json;
    let label = "inventory queue acknowledged the latest warehouse manifest and returned updated dispatch status";
    let rows = (0..80)
        .map(|i| json!({"id":i,"event":format!("Scheduled batch {i}: {label}")}))
        .collect::<Vec<_>>();
    let source = json!({"tags":vec![label;20],"items":rows}).to_string();
    let mut call = json!({"input":{"kind":"text","text":source},
        "options":{"format":"json","fidelity":"lossless","representation":"folded",
                   "compressors":["scalar_array_fold","json_prune"]}});
    assert!(
        prepare_wire(&call)["output"]
            .as_str()
            .unwrap()
            .contains("__tf_scalar_groups__")
    );
    call["options"]["fidelity"] = json!("lossy");
    call["options"]["allow_unrecoverable"] = json!(true);
    call["options"]["policy"]["keep_ratio"] = json!(0.25);
    let reply = prepare_wire(&call);
    let pruned: serde_json::Value =
        serde_json::from_str(reply["output"].as_str().unwrap()).unwrap();
    assert!(pruned["items"].as_array().unwrap().len() < rows.len());
    assert!(pruned["tags"].is_array());
}

#[test]
fn scalar_array_restore_stops_at_the_public_byte_limit() {
    use serde_json::json;
    let expanded = json!({
        "__tf_scalar_groups__":{"string":[[8192,"x".repeat(1024)]]},
        "__tf_scalar_order__":[[3,8192]],
    })
    .to_string();
    assert_restore_too_large(restore_wire(json!({"text":expanded})));
    assert!(
        tokenfold_core::decode(expanded.as_bytes(), tokenfold_core::DecodeFormat::Json).is_err()
    );
}

#[test]
fn private_restore_bounds_folded_log_expansion() {
    let template = "a".repeat(1024);
    let frame = format!("__tf_logfold1__\n[\"{template}\"]{}", "\n0".repeat(8193));
    assert_restore_too_large(restore_wire(serde_json::json!({"text": frame})));
}

#[test]
fn private_restore_bounds_dictionary_expansion() {
    let value = "a".repeat(1024);
    let data = vec![serde_json::json!({"__tf_ref__": 0}); 8193];
    let frame = serde_json::json!({"__tf_dict__": [value], "__tf_data__": data});
    assert_restore_too_large(restore_wire(serde_json::json!({"text": frame.to_string()})));
}

#[test]
fn private_restore_bounds_column_expansion() {
    let column = "a".repeat(1024);
    let rows = vec![[0]; 8193];
    let frame = serde_json::json!({"__tf_cols__": [column], "__tf_rows__": rows});
    assert_restore_too_large(restore_wire(serde_json::json!({"text": frame.to_string()})));
}

#[test]
fn private_restore_bounds_cumulative_reads_and_rebuilt_json() {
    use serde_json::json;
    use tokenfold_core::retrieval_store::RetrievalStore;

    let root = std::env::temp_dir().join(format!(
        "tokenfold-sdk-restore-limit-{}",
        std::process::id()
    ));
    let store = RetrievalStore::filesystem(root.join("retrieve"));
    let data = format!("\"{}\"", "v".repeat(RESTORE_LIMIT / 2 - 2));
    let entry = store.store(data.as_bytes(), "sdk", None).unwrap();
    let call = |text: String| {
        restore_wire(json!({"text": text, "store": {"namespace": "sdk", "data_dir": root}}))
    };
    let marker = json!({"$tf_ref": {"hash": entry.hash, "alg": "sha256", "namespace": "sdk"}});
    assert_eq!(call(entry.hash.clone())["output"], data);
    assert_eq!(
        call(json!({"hash": entry.hash, "alg": "sha256", "namespace": "other"}).to_string())["error"]
            ["code"],
        "namespace_denied"
    );
    let rebuilt = call(json!([marker, marker]).to_string()); // reads fit but JSON delimiters do not
    let padded = format!("{}\"tiny\"", " ".repeat(RESTORE_LIMIT / 2));
    let padded = store.store(padded.as_bytes(), "sdk", None).unwrap();
    let marker = json!({"$tf_ref": {"hash": padded.hash, "alg": "sha256", "namespace": "sdk"}});
    assert_eq!(call(json!([marker]).to_string())["output"], "[\"tiny\"]");
    let cumulative = call(json!([marker, marker]).to_string()); // final JSON would be small
    std::fs::remove_dir_all(root).unwrap();
    assert_restore_too_large(rebuilt);
    assert_restore_too_large(cumulative);
}

#[test]
fn private_restore_uses_only_the_clients_store_and_keeps_original_bytes() {
    use serde_json::{Value, json};
    use tokenfold_core::retrieval_store::{RetrievalStore, hex_sha256};
    use tokenfold_core::sdk::restore_json;

    let root = std::env::temp_dir().join(format!("tokenfold-sdk-restore-{}", std::process::id()));
    let store = RetrievalStore::filesystem(root.join("retrieve"));
    let capture = b"  exact original line\r\n\r\n";
    let entry = store.store(capture, "sdk", None).unwrap();
    let expired = store.store(b"expired contents", "sdk", Some(0)).unwrap();
    let frame = br#"{"__tf_cols__":["a"],"__tf_rows__":[[1],[2]]}"#;
    let encoded = store.store(frame, "sdk", None).unwrap();
    let call = |text: &str| {
        let request = json!({"text":text,"store":{"namespace":"sdk","data_dir":root}});
        serde_json::from_str::<Value>(&restore_json(&request.to_string()).unwrap()).unwrap()
    };
    let legacy = format!(
        "preview\n[tokenfold:retrieve hash={} alg=sha256 namespace=sdk bytes={} ttl=42]",
        entry.hash,
        capture.len()
    );
    for reference in [&*entry.hash, &legacy] {
        assert_eq!(
            call(reference),
            json!({"output": str::from_utf8(capture).unwrap()})
        );
    }
    assert_eq!(
        call(&encoded.hash)["output"],
        str::from_utf8(frame).unwrap()
    );
    let compact = br#"{"id":18446744073709551615,"name":"A"}"#;
    let stored_json = store.store(compact, "sdk", None).unwrap();
    let marker = |hash: &str| json!({"$tf_ref":{"hash":hash,"alg":"sha256","namespace":"sdk"}});
    assert_eq!(
        call(&json!([marker(&stored_json.hash)]).to_string())["output"],
        format!("[{}]", str::from_utf8(compact).unwrap())
    );
    let not_found = hex_sha256(b"not in the store");
    let unauthorized = json!({"hash":entry.hash,"alg":"sha256","namespace":"other"});
    for (reference, error) in [
        (expired.hash, "expired"),
        (
            json!([marker(&stored_json.hash), marker(&not_found)]).to_string(),
            "not_found",
        ),
        (unauthorized.to_string(), "namespace_denied"),
    ] {
        let reply = call(&reference);
        assert_eq!(reply["error"]["code"], error);
        assert!(reply.get("output").is_none());
    }
    std::fs::remove_dir_all(root).unwrap();
}

fn reversible_fixture() -> serde_json::Value {
    serde_json::json!({"rows": (0..20).map(|id| serde_json::json!({
        "id": u64::MAX - id,
        "detail": "Keep the entire original record in the private evidence store. ".repeat(12)
    })).collect::<Vec<_>>()})
}

fn prepare_wire(call: &serde_json::Value) -> serde_json::Value {
    serde_json::from_str(&prepare_json(&call.to_string()).unwrap()).unwrap()
}

#[test]
fn lossless_sdk_ignores_keep_ratio() {
    use serde_json::json;

    let text = reversible_fixture().to_string();
    let decision = prepare_wire(&json!({"input":{"kind":"text","text":text},
        "options":{"fidelity":"lossless","policy":{"keep_ratio":0.4}}}));
    assert_eq!(decision["output"], text);
    assert!(decision["receipt"]["retrieval"].is_null());
}

#[test]
fn typed_sdk_does_not_prune_model_less_responses_tool_history() {
    use serde_json::json;

    let detail = "An ordinary dispatch audit recorded complete inventory notes. ".repeat(12);
    for (kind, field, protected) in [
        ("job", "input", false),
        ("function_call", "arguments", true),
        ("function_call_output", "output", true),
        ("custom_tool_call", "input", true),
        ("custom_tool_call_output", "output", true),
    ] {
        let entries: Vec<_> = (0..20)
            .map(|id| json!({"type":kind,"call_id":format!("warehouse_{id}"),(field):detail}))
            .collect();
        let text = json!({"input":entries}).to_string();
        let decision = prepare_wire(&json!({
            "input":{"kind":"text","text":text},
            "options":{"format":"json","fidelity":"lossy","allow_unrecoverable":true,
                "compressors":["json_prune"],"policy":{"keep_ratio":0.1}}
        }));
        let output = decision["output"].as_str().expect("a successful response");
        if protected {
            assert!(output == text, "{kind} history must stay byte-identical");
        } else {
            let pruned: serde_json::Value = serde_json::from_str(output).unwrap();
            assert!(pruned["input"].as_array().unwrap().len() < entries.len());
        }
        assert!(decision["receipt"]["retrieval"].is_null(), "{kind}");
    }
}

#[cfg(feature = "tiktoken")]
#[test]
fn reversible_json_pruning_adapts_inline_count_to_budget_and_row_cost() {
    use serde_json::{Value, json};

    let root = std::env::temp_dir().join(format!("tokenfold-sdk-adaptive-{}", std::process::id()));
    let store = json!({"namespace":"sdk","data_dir":root});
    let retained = |target: u64, copies: usize| {
        let mut original = reversible_fixture();
        for row in original["rows"].as_array_mut().unwrap() {
            row["detail"] = json!(row["detail"].as_str().unwrap().repeat(copies));
        }
        original["rows"][10]["success"] = json!(false);
        let decision = prepare_wire(&json!({
            "input":{"kind":"text","text":original.to_string()}, "store":store,
            "options":{"fidelity":"reversible","format":"json","compressors":["json_prune"],
                       "target_tokens":target,"require_target":true}
        }));
        assert_eq!(decision["budget_status"], "met");
        assert!(decision["tokens_after"].as_u64().unwrap() <= target);
        let output: Value = serde_json::from_str(decision["output"].as_str().unwrap()).unwrap();
        let rows = output["rows"].as_array().unwrap();
        assert_eq!(rows.len(), original["rows"].as_array().unwrap().len());
        assert_eq!(rows[10], original["rows"][10]);
        let inline = rows.iter().filter(|r| r.get("$tf_ref").is_none()).count();
        assert!(inline < rows.len());
        assert_eq!(
            restore_wire(json!({"text": decision["output"],"store":store}))["output"],
            original.to_string()
        );
        inline
    };
    let baseline = retained(2400, 1);
    assert!(retained(1800, 1) < baseline);
    assert!(retained(2400, 2) < baseline);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reversible_sdk_publishes_only_markers_that_restore() {
    use serde_json::json;

    let root = std::env::temp_dir().join(format!("tokenfold-sdk-publish-{}", std::process::id()));
    let original = reversible_fixture();
    let store = json!({"namespace":"sdk", "data_dir": root});
    let call = json!({"input": {"kind":"text", "text": original.to_string()},
        "store": store, "options":{"fidelity":"reversible", "policy":{"keep_ratio":0.4}}});
    let decision = prepare_wire(&call);
    assert_eq!(decision["fidelity"], "reversible", "{decision}");
    let marker_count = decision["receipt"]["retrieval"]["marker_count"]
        .as_u64()
        .unwrap();
    assert!(marker_count > 1);
    assert_eq!(
        decision["receipt"]["pruning"]["evidence_refs"],
        marker_count
    );
    assert_eq!(decision["receipt"]["pruning"]["preview"], false);
    assert_eq!(
        restore_wire(json!({"text": decision["output"], "store":store}))["output"],
        original.to_string()
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reversible_sdk_selects_prose_and_publishes_only_an_admitted_frame() {
    use serde_json::json;
    use tokenfold_core::sdk::PrepareSession;

    let root = std::env::temp_dir().join(format!("tokenfold-sdk-prose-{}", std::process::id()));
    let filler = "The port staff checks the inventory before dispatch. ";
    let answer = "線路的重試延遲是七秒。";
    let original = format!(
        "# Dispatch\r\nIntro.\r\n{}{answer}{}\r\nEnd.\r\n",
        filler.repeat(28),
        filler.repeat(28)
    );
    let store = json!({"namespace":"sdk", "data_dir":root});
    let call = json!({"input":{"kind":"text","text":original}, "store":store,
        "options":{"fidelity":"reversible","query":"線路重試延遲是多少？"}});
    let mut preview = call.clone();
    preview["options"]["mode"] = json!("observe");
    let observed = prepare_wire(&preview);
    assert_eq!(observed["output"], original);
    assert!(
        observed["would_save"].as_u64().unwrap_or_default() > 0,
        "{observed}"
    );
    assert!(!root.exists());

    let mut disabled = call.clone();
    disabled["options"]["disable"] = json!(["text_select"]);
    assert_eq!(prepare_wire(&disabled)["output"], original);
    let mut code_hint = call.clone();
    code_hint["options"]["format"] = json!("code:rust");
    assert_eq!(prepare_wire(&code_hint)["output"], original);
    let mut protected = call.clone();
    protected["options"]["preserve_patterns"] = json!(["before dispatch"]);
    assert_eq!(prepare_wire(&protected)["output"], original);
    assert!(!root.exists());

    let mut limited = call.clone();
    limited["options"]["target_tokens"] = json!(100);
    limited["options"]["require_target"] = json!(true);
    let mut session = PrepareSession::begin(&limited.to_string(), "test").unwrap();
    let count = |id, tokens| {
        json!({"candidate_id":id,"counter_id":"test","tokens":tokens,"basis":"exact"}).to_string()
    };
    let action: serde_json::Value =
        serde_json::from_str(&session.step(&count(1, 500)).unwrap()).unwrap();
    assert_eq!(action["purpose"], "candidate");
    assert!(action["payload"].as_str().unwrap().contains("$tf_text_v1"));
    session.step(&count(2, 101)).unwrap();
    let refusal: serde_json::Value = serde_json::from_str(&session.finish().unwrap()).unwrap();
    assert_eq!(refusal["error"]["code"], "unmet");
    assert!(!root.exists());

    let mut allow_text_only = call;
    allow_text_only["options"]["compressors"] = json!(["text_select"]);
    let decision = prepare_wire(&allow_text_only);
    let output = decision["output"].as_str().unwrap();
    assert!(output.contains("$tf_text_v1") && output.contains(answer));
    assert!(
        decision["receipt"]["transforms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == "text_select" && t["status"] == "applied")
    );
    assert_eq!(
        restore_wire(json!({"text":output, "store":store}))["output"],
        original
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn explicitly_selected_search_fold_restores_path_hits_exactly() {
    use serde_json::json;
    use tokenfold_core::{DecodeFormat, decode};

    let path = r"C:\workspace\operations\incident-response\service-readiness\reference-manual\dispatch-guide.md";
    let original = [
        "active queue",
        "heartbeat still runs",
        "alternate route stays on hold",
        "keep trailing space ",
    ]
    .into_iter()
    .enumerate()
    .map(|(index, excerpt)| format!("{path}:00{}:2:{excerpt}", index + 1))
    .collect::<Vec<_>>()
    .join("\r\n");
    let mut call = json!({"input":{"kind":"text","text":original},
        "options":{"format":"search","compressors":["search_fold"],"fidelity":"lossless"}});
    let decision = prepare_wire(&call);
    assert_eq!(decision["changed"], true, "{}", decision["reason"]);
    let folded = decision["output"].as_str().unwrap();
    assert_eq!(
        folded.matches(path.replace('\\', "\\\\").as_str()).count(),
        1
    );
    assert!(
        decision["receipt"]["transforms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|step| step["id"] == "search_fold" && step["status"] == "applied")
    );
    assert_eq!(
        decode(folded.as_bytes(), DecodeFormat::Auto).unwrap(),
        original.as_bytes()
    );
    assert_eq!(restore_wire(json!({"text":folded}))["output"], original);
    call["options"]["format"] = json!("auto");
    assert_eq!(prepare_wire(&call)["output"], original);
}

#[test]
fn reversible_search_keeps_ranked_hits_and_errors_within_the_path_cap() {
    use serde_json::{Value, json};

    let root = std::env::temp_dir().join(format!("tokenfold-sdk-search-{}", std::process::id()));
    let path = r"C:\workspace\operations\incident-response\service-readiness\dispatch-guide.md";
    let original = (0..36)
        .map(|i| {
            let excerpt = match i {
                18 => "ERROR: dispatch is blocked",
                34 => "incident needle needle needle needle needle needle",
                20..=33 => "needle in a dispatch note",
                _ => "unrelated stock inventory and scheduling note",
            };
            format!("{path}:{i:03}:2:{excerpt}")
        })
        .collect::<Vec<_>>()
        .join("\r\n");
    let store = json!({"namespace":"sdk","data_dir":root});
    let mut call = json!({"input":{"kind":"text","text":original},"store":store,
        "options":{"format":"search","fidelity":"reversible","query":"unmatched topic","compressors":["search_select"]}});
    assert_eq!(prepare_wire(&call)["output"], original);
    assert!(!root.exists());
    call["options"]["query"] = json!("incident needle");
    let too_many_errors = original.replace("unrelated stock", "fatal: unrelated stock");
    let mut protected = call.clone();
    protected["input"]["text"] = json!(too_many_errors);
    assert_eq!(prepare_wire(&protected)["output"], too_many_errors);
    assert!(!root.exists());

    let mut both = call.clone();
    both["options"]["compressors"] = json!(["search_fold", "search_select"]);
    let mut lossless = both.clone();
    lossless["options"]["fidelity"] = json!("lossless");
    let folded = prepare_wire(&lossless);
    assert_eq!(folded["changed"], true);
    both["options"]["target_tokens"] = folded["tokens_after"].clone();
    both["options"]["require_target"] = json!(true);
    assert_eq!(prepare_wire(&both)["output"], folded["output"]);
    assert!(!root.exists());

    let decision = prepare_wire(&call);
    assert_eq!(decision["changed"], true, "{decision}");
    let output = decision["output"].as_str().unwrap();
    let frame: Value = serde_json::from_str(output).unwrap();
    let kept = frame["$tf_text_v1"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .concat();
    assert!(kept.contains(":018:2:ERROR: dispatch is blocked"));
    assert!(kept.contains(":034:2:incident needle"));
    assert_eq!(kept.matches(path).count(), 8);
    assert!(
        decision["receipt"]["transforms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|step| step["id"] == "search_select" && step["status"] == "applied")
    );
    assert_eq!(
        restore_wire(json!({"text":output,"store":store}))["output"],
        original
    );
    call["options"]["target_tokens"] = decision["tokens_after"].clone();
    call["options"]["require_target"] = json!(true);
    let targeted = prepare_wire(&call);
    assert_eq!(targeted["output"], output, "{}", targeted["reason"]);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn table_fold_is_opt_in_and_restores_exact_cells_without_a_store() {
    use serde_json::json;

    let cell = "inventory reconciliation requires independent confirmation from the dispatch and receiving teams before release";
    for (header, row) in [
        (
            "id,description,count",
            "{},\"note, \"\"verified\"\" <cell>\",9",
        ),
        ("id\tdescription\tcount", "{}\t<cell>\t9"),
        (
            "| ID | Description | Count |\r\n| --- | --- | --- |",
            "| {} | <cell> | 9 |",
        ),
        ("ID   Description\r\n---  -----------", "{}  <cell>"),
    ] {
        let mut original = header.to_owned();
        for id in 0..32 {
            original.push_str("\r\n");
            original.push_str(
                &row.replace("{}", &format!("{id:03}"))
                    .replace("<cell>", cell),
            );
        }
        let mut call = json!({"input":{"kind":"text","text":original},
            "options":{"fidelity":"lossless"}});
        // Existing presets can still apply log_field_fold to templated rows.
        let default = prepare_wire(&call);
        let mut disabled = call.clone();
        disabled["options"]["disable"] = json!(["table_fold"]);
        assert_eq!(default["output"], prepare_wire(&disabled)["output"]);
        assert_eq!(
            restore_wire(json!({"text": default["output"]}))["output"],
            original
        );
        call["options"]["compressors"] = json!(["table_fold"]);
        call["options"]["mode"] = json!("observe");
        let preview = prepare_wire(&call);
        assert_eq!(preview["output"], original);
        assert!(
            preview["would_save"].as_u64().unwrap_or_default() > 0,
            "{header}: {preview}"
        );

        call["options"]["mode"] = json!("optimize");
        let actual = prepare_wire(&call);
        assert_eq!(actual["changed"], true, "{header}: {actual}");
        assert_eq!(actual["saved"], preview["would_save"]);
        assert_eq!(
            restore_wire(json!({"text":actual["output"]}))["output"],
            original
        );
        call["options"]["disable"] = json!(["native_folds"]);
        assert_eq!(prepare_wire(&call)["output"], original);

        let malformed = format!("{original}\r\nx");
        call["options"]["disable"] = json!([]);
        call["input"]["text"] = json!(malformed);
        assert_eq!(prepare_wire(&call)["output"], malformed);
    }
}

#[test]
fn reversible_structured_text_publishes_only_admitted_restorable_frames() {
    use serde_json::{Value, json};

    for (case, header, row, tail) in [
        #[cfg(feature = "html")]
        (
            "html",
            "<!doctype html><html><body><nav>",
            "navigation link {}\r\n",
            "</nav><main><p>Visible text</p></main></body></html>",
        ),
        (
            "csv",
            "name,region,balance\r\n",
            "customer-{},south,10\r\n",
            "priority,north,42\r\n",
        ),
        (
            "tsv",
            "name\tregion\tbalance\r\n",
            "customer-{}\tsouth\t10\r\n",
            "priority\tnorth\t42\r\n",
        ),
        (
            "markdown",
            "| Name | Age |\n| --- | --- |\n",
            "| Bob{} | 25 |\n",
            "| priority | 42 |\n",
        ),
        (
            "fixed",
            "Name          Age\n------------  ---\n",
            "Bob{}        25\n",
            "priority      42\n",
        ),
        (
            "toml",
            "[service]\r\nhost = \"localhost\"\r\n",
            "# deployment note {}\r\n",
            "port = 5800\r\n",
        ),
        (
            "yaml",
            "service:\n  host: localhost\n",
            "  # deployment note {}\n",
            "  port: 5800\n",
        ),
        (
            "ini",
            "[service]\nhost=localhost\n",
            "; deployment note {}\n",
            "port=5800\n",
        ),
    ] {
        let table = matches!(case, "csv" | "tsv" | "markdown" | "fixed");
        let id = match case {
            "html" => "html_extract",
            _ if table => "table_select",
            _ => "config_compact",
        };
        let root =
            std::env::temp_dir().join(format!("tokenfold-sdk-{case}-{}", std::process::id()));
        let store = json!({"namespace":"sdk","data_dir":root});
        let filler = (0..180)
            .map(|i| row.replace("{}", &format!("{i:03}")))
            .collect::<String>();
        let original = format!("{header}{filler}{tail}");
        let mut call = json!({"input":{"kind":"text","text":original},
            "options":{"compressors":[id],"policy":{"keep_ratio":0.3}}});
        if table {
            call["options"]["query"] = json!("priority");
        }
        assert_eq!(prepare_wire(&call)["output"], original, "{case}");
        call["options"]["fidelity"] = json!("reversible");
        assert_eq!(prepare_wire(&call)["error"]["code"], "needs_store");
        call["store"] = store.clone();

        let mut preview = call.clone();
        preview["options"]["mode"] = json!("observe");
        let observed = prepare_wire(&preview);
        assert_eq!(observed["output"], original, "{case}");
        assert!(
            observed["would_save"].as_u64().unwrap_or_default() > 0,
            "{case}: {observed}"
        );

        let mut protected = call.clone();
        protected["options"]["preserve_patterns"] = json!(["037"]);
        assert_eq!(prepare_wire(&protected)["output"], original, "{case}");
        #[cfg(feature = "html")]
        if case == "html" {
            let secret = original.replace("037", &format!("ghp_{}", "A".repeat(36)));
            let mut screened = call.clone();
            screened["input"]["text"] = json!(secret);
            let reply = prepare_wire(&screened);
            assert_eq!(reply["output"], secret);
            assert_eq!(reply["reason"], "secret_detected");
            assert!(!reply["receipt"].to_string().contains("ghp_"));
        }
        let mut hard = call.clone();
        hard["options"]["target_tokens"] = json!(1);
        hard["options"]["require_target"] = json!(true);
        let refused = prepare_wire(&hard);
        assert_eq!(refused["error"]["code"], "unmet", "{case}");
        assert!(refused.get("output").is_none());
        assert!(!root.exists(), "{case}");

        let decision = prepare_wire(&call);
        assert_eq!(decision["changed"], true, "{case}: {decision}");
        assert_eq!(decision["fidelity"], "reversible");
        assert!(decision["saved"].as_u64().unwrap_or_default() > 0);
        let output = decision["output"].as_str().unwrap();
        let frame: Value = serde_json::from_str(output).unwrap();
        let parts = frame["$tf_text_v1"].as_array().unwrap();
        let visible = parts.iter().filter_map(Value::as_str).collect::<String>();
        if case == "html" {
            assert_eq!(visible, "Visible text");
        } else if table {
            assert!(
                visible.starts_with(header) && visible.ends_with(tail),
                "{case}"
            );
        } else {
            assert_eq!(visible, format!("{header}{tail}"));
        }
        let markers = parts.iter().filter(|p| p.get("$tf_ref").is_some()).count();
        assert!(markers > 0);
        assert_eq!(decision["receipt"]["retrieval"]["marker_count"], markers);
        assert!(
            decision["receipt"]["transforms"]
                .as_array()
                .unwrap()
                .iter()
                .any(|step| step["id"] == id && step["status"] == "applied")
        );
        assert_eq!(
            restore_wire(json!({"text":output,"store":store}))["output"],
            original,
            "{case}"
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn reversible_log_keeps_diagnostics_and_restores_crlf() {
    use serde_json::{Value, json};

    let root =
        std::env::temp_dir().join(format!("tokenfold-sdk-log-select-{}", std::process::id()));
    let store = json!({"namespace":"sdk","data_dir":root});
    let failure = "2026-12-10T20:00:02Z WARNING: slow ledger check\r\nthread 'inventory' panicked at check.rs:18:\r\nassertion left == right failed\r\nstack backtrace:\r\n   0: inventory::reconcile\r\n\r\n             at ./src/check.rs:18:3\r\n";
    let summary = "test result: FAILED. 8 passed; 1 failed; 0 ignored";
    let relevant = "INFO: inventory reconciliation matched the staging ledger\r\n";
    let filler =
        "INFO: workers fetched generic reserves and staged an ordinary queue entry\r\n".repeat(24);
    let original = format!(
        "Compiling dispatch v1.2.3\r\n{filler}{relevant}{filler}{failure}{filler}{summary}"
    );
    let mut call = json!({"input":{"kind":"text","text":original},"store":store,
        "options":{"format":"build_log","fidelity":"reversible","compressors":["log_select"],"query":"staging ledger"}});
    let mut too_small = call.clone();
    too_small["options"]["policy"]["keep_ratio"] = json!(0.01);
    assert_eq!(prepare_wire(&too_small)["output"], original);
    assert!(!root.exists());

    let mut both = call.clone();
    both["options"]["compressors"] = json!(["log_field_fold", "log_select"]);
    let mut lossless = both.clone();
    lossless["options"]["fidelity"] = json!("lossless");
    let folded = prepare_wire(&lossless);
    assert_eq!(folded["changed"], true);
    both["options"]["target_tokens"] = folded["tokens_after"].clone();
    both["options"]["require_target"] = json!(true);
    assert_eq!(prepare_wire(&both)["output"], folded["output"]);
    assert!(!root.exists());

    let decision = prepare_wire(&call);
    assert_eq!(decision["changed"], true, "{}", decision["error"]);
    let marked = decision["output"].as_str().unwrap();
    let frame: Value = serde_json::from_str(marked).unwrap();
    let kept = frame["$tf_text_v1"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect::<String>();
    assert!(kept.contains(failure));
    assert!(kept.contains(relevant));
    assert!(kept.contains(summary));
    assert!(!kept.contains(&filler));
    assert_eq!(
        restore_wire(json!({"text":marked,"store":store}))["output"],
        original
    );
    assert!(
        decision["receipt"]["transforms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|step| step["id"] == "log_select" && step["status"] == "applied")
    );

    call["options"].as_object_mut().unwrap().remove("query");
    assert_eq!(prepare_wire(&call)["changed"], true);
    call["options"]["fidelity"] = json!("lossless");
    assert_eq!(prepare_wire(&call)["output"], original);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reversible_diff_keeps_headers_and_changes_and_restores_omitted_hunks() {
    use serde_json::{Value, json};

    let root =
        std::env::temp_dir().join(format!("tokenfold-sdk-diff-select-{}", std::process::id()));
    let store = json!({"namespace":"sdk","data_dir":root});
    let far = " this is ordinary surrounding code far away from the dispatch edit\r\n".repeat(10);
    let near = " dispatch context adjacent to the edit\r\n";
    let material = "-retry(old_route);\r\n+retry(new_route);\r\n";
    let indented = "-                let record = read_legacy_dispatch_manifest_from_local_cache();\r\n+let record = read_legacy_dispatch_manifest_from_local_cache();\r\n".repeat(10);
    let lock = "-name = \"legacy_dispatch dependency resolver configuration from archive\"\r\n+name = \"current_dispatch dependency resolver configuration from registry\"\r\n".repeat(12);
    let original = format!(
        "diff --git a/src/dispatch.rs b/src/dispatch.rs\r\n--- a/src/dispatch.rs\r\n+++ b/src/dispatch.rs\r\n@@ -1,23 +1,23 @@ route\r\n{far}{near}{material}{near}{far}@@ -80,10 +80,10 @@ formatting\r\n{indented}diff --git a/Cargo.lock b/Cargo.lock\r\n--- a/Cargo.lock\r\n+++ b/Cargo.lock\r\n@@ -1,12 +1,12 @@ metadata\r\n{lock}\\ No newline at end of file"
    );
    let mut call = json!({"input":{"kind":"text","text":original},"store":store,
        "options":{"format":"diff","fidelity":"reversible","compressors":["diff_select"]}});
    let inconsistent = original.replacen("-1,23", "-1,22", 1);
    call["input"]["text"] = json!(inconsistent);
    assert_eq!(prepare_wire(&call)["output"], inconsistent);
    assert!(!root.exists());

    call["input"]["text"] = json!(original);
    let reply = prepare_wire(&call);
    assert_eq!(reply["changed"], true, "{}", reply["error"]);
    let output = reply["output"].as_str().unwrap();
    let frame: Value = serde_json::from_str(output).unwrap();
    let parts = frame["$tf_text_v1"].as_array().unwrap();
    let kept = parts.iter().filter_map(Value::as_str).collect::<String>();
    for line in original.lines().filter(|line| {
        ["diff --git", "--- ", "+++ ", "@@ "]
            .iter()
            .any(|prefix| line.starts_with(prefix))
    }) {
        assert!(kept.contains(line), "missing header: {line}");
    }
    assert!(kept.contains(material) && kept.contains(near));
    assert_eq!(kept.matches("this is ordinary surrounding code").count(), 2);
    assert!(!kept.contains("read_legacy_dispatch_manifest"));
    assert!(!kept.contains("dependency resolver configuration"));
    assert!(parts.iter().any(|part| part.get("$tf_ref").is_some()));
    assert_eq!(
        restore_wire(json!({"text":output,"store":store}))["output"],
        original
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn native_lossless_folds_restore_path_lines_and_stanzas_with_one_disable_switch() {
    use serde_json::json;

    let path =
        r"C:\fixture workspace\dispatch runbooks\incident backup\deployment references\2026-12-10\";
    let paths = (0..10)
        .map(|id| format!("{path}report {id}.md"))
        .collect::<Vec<_>>()
        .join("\r\n");
    let line = "repeated diagnostic from the dispatch worker preserves the trailing space \r\n";
    let lines = format!("{}{line}tail without a newline", line.repeat(15));
    let stanza = "inventory stage finished; counters remain stable\r\nnext handoff still waits for the dispatcher\r\n \r\n\r\n";
    let stanzas = format!("{}final stanza stays inline", stanza.repeat(12));
    for (id, original) in [
        ("path_fold", paths),
        (
            "path_fold",
            (0..10)
                .map(|id| format!("{path}team{id}\\report.md\n"))
                .collect(),
        ),
        ("line_runs", lines),
        ("stanza_runs", stanzas),
    ] {
        let mut call = json!({"input":{"kind":"text","text":original},
            "options":{"format":"text","fidelity":"lossless","compressors":[id]}});
        let reply = prepare_wire(&call);
        assert_eq!(reply["changed"], true, "{id}: {}", reply["error"]);
        assert_eq!(
            restore_wire(json!({"text":reply["output"]}))["output"],
            original
        );
        assert!(
            reply["receipt"]["transforms"]
                .as_array()
                .unwrap()
                .iter()
                .any(|step| step["id"] == id && step["status"] == "applied")
        );
        call["options"]["disable"] = json!(["native_folds"]);
        assert_eq!(prepare_wire(&call)["output"], original);
    }
    let hits = (0..8)
        .map(|id| format!("{path}report.md:{id}:hit"))
        .collect::<Vec<_>>()
        .join("\r\n");
    let guarded = json!({"input":{"kind":"text","text":hits},
        "options":{"format":"search","fidelity":"lossless","compressors":["search_fold"],"disable":["native_folds"]}});
    assert_eq!(prepare_wire(&guarded)["output"], hits);
}

#[test]
fn mixed_sections_splice_json_and_restore_exact_crlf_and_unicode() {
    use serde_json::json;

    let rows = (0..22)
        .map(|i| {
            json!({
                "very_long_repeated_worker_route_identifier": i,
                "long_repeated_worker_status_description": "inventory ready",
                "long_repeated_timestamp_checkpoint_value": u64::MAX,
            })
        })
        .collect::<Vec<_>>();
    let compact = serde_json::to_string(&rows).unwrap();
    let pretty = serde_json::to_string_pretty(&rows)
        .unwrap()
        .replace('\n', "\r\n");
    let code = "```rust\r\nlet same = r#\"{\"do not edit\": true}\"#;\r\n```\r\n";
    let prefix = "結果: worker report follows\r\n";
    let suffix = "\r\nend of report\r\n[tokenfold:retrieve literal SDK log text]";
    for (span, representation) in [(&compact, "folded"), (&pretty, "json")] {
        let original = format!("{prefix}{code}~~~json\r\n{span}\r\n~~~{suffix}");
        let mut call = json!({"input":{"kind":"text","text":original},
            "options":{"format":"text","fidelity":"lossless","representation":representation,
                       "compressors":["mixed_sections"]}});
        let decision = prepare_wire(&call);
        assert_eq!(decision["changed"], true, "{}", decision["error"]);
        let frame = decision["output"].as_str().unwrap();
        assert!(frame.contains(&format!("{prefix}{code}~~~json\r\n")));
        assert!(frame.ends_with(&format!("\r\n~~~{suffix}")));
        assert!(!frame.contains(span));
        assert_eq!(restore_wire(json!({"text":frame}))["output"], original);
        call["input"]["text"] = json!(frame);
        assert_eq!(prepare_wire(&call)["output"], frame);
        call["input"]["text"] = json!(original);
        call["options"]["disable"] = json!(["mixed_sections"]);
        assert_eq!(prepare_wire(&call)["output"], original);
    }
}

#[test]
fn reversible_mixed_sections_commit_log_and_diff_originals_without_editing_other_text() {
    use serde_json::{Value, json};

    let root = std::env::temp_dir().join(format!("tokenfold-mixed-select-{}", std::process::id()));
    let store = json!({"namespace":"sdk","data_dir":root});
    let lead = "dispatch 東: preserve this explanatory preface\r\n";
    let json_span = "payload = {\"original\": 18446744073709551615}\r\n";
    let fence = "```rust\r\n    not a removable diagnostic or diff context\r\n```\r\n";
    let noise = "INFO: ordinary inventory sweep collected a different staging worker batch\r\n";
    let diagnostic =
        "ERROR: inventory ledger unavailable\r\n    retry exhausted at dispatch.rs:12\r\n";
    let summary = "test result: FAILED. 1 failed\r\n";
    let context =
        " unchanged context containing the dispatch inventory cache synchronization details\r\n";
    let patch_header = "diff --git a/dispatch.rs b/dispatch.rs\r\n--- a/dispatch.rs\r\n+++ b/dispatch.rs\r\n@@ -1,21 +1,21 @@ inventory\r\n";
    let changes = "-old failure handler\r\n+new exact failure handler\r\n";
    let original = format!(
        "{lead}{json_span}{fence}Compiling dispatch v1.2.3\r\n{}{diagnostic}{}{summary}{patch_header}{}{changes}{}trailing notes",
        noise.repeat(22),
        noise.repeat(18),
        context.repeat(10),
        context.repeat(10)
    );
    let mut call = json!({"input":{"kind":"text","text":original},"store":store,
        "options":{"format":"text","fidelity":"reversible","representation":"json",
                   "compressors":["mixed_sections"],"policy":{"keep_ratio":0.55}}});
    let mut preview = call.clone();
    preview["options"]["mode"] = json!("observe");
    assert_eq!(prepare_wire(&preview)["output"], original);
    assert!(!root.exists());
    let mut target = call.clone();
    target["options"]["require_target"] = json!(true);
    target["options"]["target_tokens"] = json!(1);
    assert!(prepare_wire(&target)["output"].is_null());
    assert!(!root.exists());

    let decision = prepare_wire(&call);
    let output = decision["output"]
        .as_str()
        .expect("ordinary request is admissible");
    let value: Value = serde_json::from_str(output).expect("expected a reversible mixed frame");
    let parts = value["$tf_text_v1"]
        .as_array()
        .expect("expected mixed references");
    let retained = parts.iter().filter_map(Value::as_str).collect::<String>();
    for exact in [
        lead,
        json_span,
        fence,
        diagnostic,
        summary,
        patch_header,
        changes,
        "trailing notes",
    ] {
        assert!(retained.contains(exact), "must keep {exact:?}");
    }
    assert!(!retained.contains(noise));
    assert!(retained.matches(context).count() < 20);
    assert!(
        parts
            .iter()
            .filter(|part| part.get("$tf_ref").is_some())
            .count()
            >= 2
    );
    assert_eq!(
        restore_wire(json!({"text":output,"store":store}))["output"],
        original
    );
    assert!(
        decision["receipt"]["transforms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|step| step["id"] == "mixed_sections" && step["status"] == "applied")
    );

    call["options"]["disable"] = json!(["mixed_sections"]);
    assert_eq!(prepare_wire(&call)["output"], original);
    std::fs::remove_dir_all(&root).unwrap();
    std::fs::write(&root, "not a retrieval directory").unwrap();
    call["options"]["disable"] = json!([]);
    let refused = prepare_wire(&call);
    assert!(
        !refused["output"]
            .as_str()
            .is_some_and(|output| output.contains("\"$tf_ref\""))
    );
    std::fs::remove_file(root).unwrap();
}

#[test]
fn reversible_mixed_shell_sections_respect_the_configured_character_floor() {
    use serde_json::json;

    let root = std::env::temp_dir().join(format!(
        "tokenfold-mixed-shell-floor-{}",
        std::process::id()
    ));
    let noise = ('a'..='z').map(|letter| format!("INFO: inventory worker {letter} processed a different phase of the dispatch ledger\r\n")).collect::<String>();
    let original = format!(
        "Run output follows\r\nCompiling queue v1.2.3\r\n{noise}ERROR: inventory ledger unavailable\r\ntest result: FAILED. 1 failed\r\nEnd of run."
    );
    let call = json!({"input":{"kind":"text","text":original},
        "store":{"namespace":"sdk","data_dir":root},
        "options":{"format":"build_log","fidelity":"reversible","compressors":["mixed_sections"],
                   "policy":{"keep_ratio":0.6,"shell_lossy_min_chars":original.chars().count() + 1}}});
    let result = prepare_wire(&call);
    let output = result["output"]
        .as_str()
        .expect("shell text stays admissible");
    assert!(!output.contains("$tf_ref"));
    assert_eq!(restore_wire(json!({"text":output}))["output"], original);
    assert!(!root.exists());
}

#[test]
fn terminal_cleanup_folds_complete_controls_and_restores_exact_bytes() {
    use serde_json::json;

    let title = "\x1b]2;Inventory dispatch monitor and queue identifier\x07";
    let hyperlink = "\x1b]8;;https://example.invalid/runbooks/inventory-staging\x1b\\";
    let original = (0..12)
        .map(|id| format!("{title}\x1b[?25l\x1b[1;38:2:2:4:8m{hyperlink}worker 東京 {id}\x1b]8;;\x1b\\\x1b[0m\x1b[?25h\r\n"))
        .collect::<String>();
    let mut call = json!({"input":{"kind":"text","text":original},
        "options":{"format":"build_log","fidelity":"lossless","compressors":["terminal_cleanup"]}});
    let decision = prepare_wire(&call);
    let frame = decision["output"].as_str().unwrap();
    assert_eq!(decision["changed"], true, "{decision}");
    assert!(!frame.contains('\x1b'));
    assert!(frame.contains("worker 東京 11"));
    assert_eq!(restore_wire(json!({"text":frame}))["output"], original);
    call["options"]["disable"] = json!(["terminal_cleanup"]);
    assert_eq!(prepare_wire(&call)["output"], original);
    call["options"]["disable"] = json!([]);
    let styled: String = (0..40)
        .map(|i| format!("\x1b[1m\x1b[91merror\x1b[0m: invalid symbol {i}\r\n"))
        .collect();
    call["input"]["text"] = json!(styled);
    let decision = prepare_wire(&call);
    let frame = decision["output"].as_str().unwrap();
    assert!(frame.starts_with("__tf_sgr1__\n"));
    assert_eq!(restore_wire(json!({"text":frame}))["output"], styled);
    let short = "\x1b[1mwarning: unmatched field\x1b[0m\n".repeat(48);
    call["input"]["text"] = json!(short);
    let decision = prepare_wire(&call);
    let frame = decision["output"].as_str().unwrap();
    assert!(!frame.starts_with("__tf_sgr2__\n"));
    assert_eq!(restore_wire(json!({"text":frame}))["output"], short);
    for control in [
        "\x1b[2J",
        "\x1b]52;c;YQ==\x07",
        "\x1b]8;;unfinished",
        "\x1b]2;ambiguous title\u{009c}visible text\x07",
        "\x1b[31",
    ] {
        let ambiguous = format!("{original}{control}");
        call["input"]["text"] = json!(ambiguous);
        assert_eq!(prepare_wire(&call)["output"], ambiguous);
    }
}

#[test]
fn terminal_redraw_preserves_each_progress_value_and_rejects_other_erases() {
    use serde_json::json;

    let bar = "█".repeat(48);
    let original: String = (0..32)
        .map(|id| {
            format!(
                "\x1b[90m{bar}\x1b[0m step {id}\r\x1b[2K\x1b[90m{bar}\x1b[0m done {id}\n\x1b[?25h"
            )
        })
        .collect();
    let mut call = json!({"input":{"kind":"text","text":original},
        "options":{"format":"build_log","fidelity":"lossless","compressors":["terminal_cleanup"]}});
    let reply = prepare_wire(&call);
    let frame = reply["output"].as_str().unwrap();
    assert!(frame.len() < original.len());
    assert!(!frame.contains(['\x1b', '\r']));
    assert!(frame.contains("step 31") && frame.contains("done 31"));
    assert_eq!(restore_wire(json!({"text":frame}))["output"], original);
    for other in ["\r", "\x1b[2K", "\r\x1b[2J", "\r\x1b[K", "\r\x1b[2"] {
        let invalid = format!("{original}{other}");
        call["input"]["text"] = json!(invalid);
        assert_eq!(prepare_wire(&call)["output"], invalid);
    }
}

#[test]
fn reversible_terminal_cleanup_elides_dense_decoration_not_diagnostics() {
    use serde_json::{Value, json};

    let root = std::env::temp_dir().join(format!("tokenfold-terminal-{}", std::process::id()));
    let store = json!({"namespace":"sdk","data_dir":root});
    let noise = (0..24)
        .map(|id| format!("\x1b]2;dispatch console progress step {id}, checking a different package\x07\x1b[?25l\x1b[?25h\r\n"))
        .collect::<String>();
    let diagnostic = "\x1b[31mERROR: inventory database unreachable\x1b[0m\r\n";
    let original = format!(
        "Inventory verification starts\r\n{noise}{diagnostic}Inventory verification failed"
    );
    let mut call = json!({"input":{"kind":"text","text":original},"store":store,
        "options":{"format":"build_log","fidelity":"reversible","compressors":["terminal_cleanup"]}});
    call["options"]["disable"] = json!(["terminal_cleanup"]);
    assert_eq!(prepare_wire(&call)["output"], original);
    assert!(!root.exists());
    call["options"]["disable"] = json!([]);
    let decision = prepare_wire(&call);
    assert_eq!(decision["changed"], true, "{decision}");
    let frame = decision["output"].as_str().unwrap();
    let parsed: Value = serde_json::from_str(frame).unwrap();
    let parts = parsed["$tf_text_v1"].as_array().unwrap();
    assert_eq!(
        parts
            .iter()
            .filter(|part| part.get("$tf_ref").is_some())
            .count(),
        1
    );
    assert!(
        parts
            .iter()
            .filter_map(Value::as_str)
            .any(|part| part.contains(diagnostic))
    );
    assert_eq!(
        restore_wire(json!({"text":frame,"store":store}))["output"],
        original
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reversible_sdk_record_selection_keeps_whole_records_and_one_marker_per_run() {
    use serde_json::{Value, json};

    let root = std::env::temp_dir().join(format!("tokenfold-sdk-records-{}", std::process::id()));
    let filler = "Dispatch staff counted reserve stock. Storage remained unchanged.\r\n".repeat(22);
    let record = "Station nine retry delay is seven seconds. Its fallback remains enabled.\r\n";
    let original = format!("Dispatch register.\r\n{filler}{record}{filler}End of register.\r\n");
    let store = json!({"namespace":"sdk","data_dir":root});
    let mut call = json!({"input":{"kind":"text","text":original},"store":store,
        "options":{"fidelity":"reversible","query":"unmatched topic","compressors":["record_select"]}});
    assert_eq!(prepare_wire(&call)["output"], original);
    assert!(!root.exists());
    call["options"]["query"] = json!("station nine retry delay");
    let decision = prepare_wire(&call);
    let output = decision["output"].as_str().unwrap();
    let frame: Value = serde_json::from_str(output).unwrap();
    let parts = frame["$tf_text_v1"].as_array().unwrap();
    assert!(
        parts
            .iter()
            .filter_map(Value::as_str)
            .any(|part| part.contains(record))
    );
    assert_eq!(
        parts
            .iter()
            .filter(|part| part.get("$tf_ref").is_some())
            .count(),
        2
    );
    assert_eq!(decision["receipt"]["retrieval"]["marker_count"], 2);
    assert!(
        decision["receipt"]["transforms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|step| step["id"] == "record_select" && step["status"] == "applied")
    );
    assert_eq!(
        restore_wire(json!({"text":output,"store":store}))["output"],
        original
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reversible_sdk_falls_back_when_sentence_markers_cannot_pay_for_themselves() {
    use serde_json::json;

    let root = std::env::temp_dir().join(format!(
        "tokenfold-sdk-record-fallback-{}",
        std::process::id()
    ));
    let original = format!(
        "Dispatch starts.\r\n{}Dispatch ends.\r\n",
        "Needle match. Other details omitted.\r\n".repeat(40)
    );
    let store = json!({"namespace":"sdk","data_dir":root});
    let mut call = json!({"input":{"kind":"text","text":original},"store":store,
        "options":{"fidelity":"reversible","query":"needle","compressors":["text_select","record_select"],"disable":["record_select"]}});
    let sentences_only = prepare_wire(&call);
    assert_eq!(
        sentences_only["changed"], false,
        "{}",
        sentences_only["receipt"]["transforms"]
    );
    assert!(!root.exists());
    call["options"]["disable"] = json!([]);
    let decision = prepare_wire(&call);
    assert_eq!(decision["receipt"]["retrieval"]["marker_count"], 1);
    assert!(
        decision["receipt"]["transforms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|step| step["id"] == "record_select" && step["status"] == "applied")
    );
    assert_eq!(
        restore_wire(json!({"text":decision["output"],"store":store}))["output"],
        original
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reversible_sdk_offloads_large_nested_json_strings() {
    use serde_json::{Value, json};

    let root = std::env::temp_dir().join(format!("tokenfold-sdk-leaves-{}", std::process::id()));
    let opaque = "v8.4~Q_n-38:".repeat(420);
    let filler = "The port staff checks inventory before dispatch. ".repeat(55);
    let answer = "線路的重試延遲是七秒。";
    let prose = format!("# Dispatch\r\nIntro.\r\n{filler}{answer}{filler}\r\nEnd.\r\n");
    let original =
        json!({"payload":{"a/b~c": opaque,"memo":prose}, "tag":"keep", "id":u64::MAX}).to_string();
    let store = json!({"namespace":"sdk", "data_dir":root});
    let mut call = json!({"input":{"kind":"text","text":original}, "store":store,
        "options":{"fidelity":"reversible","query":"線路重試延遲是多少？","mode":"observe"}});
    let preview = prepare_wire(&call);
    assert_eq!(preview["output"], original);
    assert!(preview["would_save"].as_u64().unwrap_or_default() > 0);
    assert!(!root.exists());
    call["options"]["mode"] = json!("optimize");
    let mut disabled = call.clone();
    disabled["options"]["disable"] = json!(["json_string_offload"]);
    assert_eq!(prepare_wire(&disabled)["output"], original);
    assert!(!root.exists());
    let mut keep = call.clone();
    keep["options"]["policy"] = json!({"keep_ratio":1.0});
    assert_eq!(prepare_wire(&keep)["changed"], false);
    assert!(!root.exists());
    let mut hard = call.clone();
    hard["options"]["target_tokens"] = json!(1);
    hard["options"]["require_target"] = json!(true);
    assert_eq!(prepare_wire(&hard)["error"]["code"], "unmet");
    assert!(!root.exists());
    let admitted = prepare_wire(&call);
    let marked = admitted["output"].as_str().unwrap();
    let parsed: Value = serde_json::from_str(marked).unwrap();
    assert!(parsed["payload"]["a/b~c"]["$tf_ref"]["hash"].is_string());
    assert!(parsed["payload"]["memo"]["$tf_text_v1"].is_array() && marked.contains(answer));
    assert_eq!(parsed["tag"], "keep");
    assert_eq!(parsed["id"], u64::MAX);
    assert!(admitted["receipt"]["pruning"].is_null());
    assert_eq!(
        restore_wire(json!({"text":marked,"store":store}))["output"],
        original
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reversible_json_offload_keeps_the_complete_typed_error_row_inline() {
    use serde_json::{Value, json};

    let root =
        std::env::temp_dir().join(format!("tokenfold-sdk-error-leaf-{}", std::process::id()));
    let failure = json!({
        "id": 3,
        "status": "error",
        "detail": "v8.4~Q_n-38:".repeat(420)
    });
    let mut rows = (0..8)
        .map(|id| json!({"id":id,"detail":"An ordinary successful inventory record. ".repeat(35)}))
        .collect::<Vec<_>>();
    rows[3] = failure.clone();
    let source = json!({"rows":rows,"artifact":"v8.5~Q_n-39:".repeat(420)}).to_string();
    let store = json!({"namespace":"sdk", "data_dir":root});
    let reply = prepare_wire(&json!({
        "input":{"kind":"text","text":source},
        "store":store,
        "options":{"format":"json","fidelity":"reversible","policy":{"keep_ratio":0.1}}
    }));
    let wire = reply["output"].as_str().unwrap();
    let marked: Value = serde_json::from_str(wire).unwrap();
    let restored = restore_wire(json!({"text":wire,"store":store}));
    std::fs::remove_dir_all(root).unwrap();

    assert!(
        reply["receipt"]["pruning"]["pruned_items"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert!(marked["artifact"]["$tf_ref"]["hash"].is_string());
    assert_eq!(restored["output"], source);
    assert!(
        marked["rows"][3] == failure,
        "the complete typed error row, including its opaque diagnostic, must stay inline"
    );
}

#[test]
fn numeric_summary_keeps_precise_extrema_and_recovers_the_exact_array() {
    use serde_json::{Value, json};

    let root = std::env::temp_dir().join(format!("tokenfold-sdk-numeric-{}", std::process::id()));
    let mut samples = Vec::with_capacity(192);
    for _ in 0..96 {
        samples.extend([
            json!(9_007_199_254_740_993u64),
            json!(9_007_199_254_740_992.0),
        ]);
    }
    let source = json!({"metrics":{"samples":samples},"unchanged":u64::MAX}).to_string();
    let store = json!({"namespace":"sdk","data_dir":root});
    let call = json!({"input":{"kind":"text","text":source},"store":store,
        "options":{"format":"json","fidelity":"reversible","compressors":["json_numeric_summary"]}});
    let reply = prepare_wire(&call);
    assert_eq!(reply["changed"], true, "{reply}");
    let wire = reply["output"].as_str().unwrap();
    let mut output: Value = serde_json::from_str(wire).unwrap();
    let summary = &mut output["metrics"]["samples"]["$tf_numeric_summary_v1"];
    assert_eq!(summary["count"], samples.len());
    assert_eq!(summary["min"], json!(9_007_199_254_740_992.0));
    assert_eq!(summary["max"], json!(9_007_199_254_740_993u64));
    assert!(summary["source"]["$tf_ref"]["hash"].is_string());
    assert_eq!(
        restore_wire(json!({"text":wire,"store":store}))["output"],
        source
    );
    let mut other_store = store.clone();
    other_store["namespace"] = json!("other");
    assert_eq!(
        restore_wire(json!({"text":wire,"store":other_store}))["error"]["code"],
        "namespace_denied"
    );
    summary["count"] = json!(samples.len() - 1);
    let malformed = restore_wire(json!({"text":output.to_string(),"store":store}));
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(malformed["error"]["code"], "bad_option");
}

#[test]
fn numeric_summary_preview_makes_no_store_writes() {
    use serde_json::json;

    let root = std::env::temp_dir().join(format!(
        "tokenfold-sdk-numeric-preview-{}",
        std::process::id()
    ));
    let source = json!((1..=256).map(|n| n * -1_000_003).collect::<Vec<_>>()).to_string();
    let mut call = json!({"input":{"kind":"text","text":source},
        "store":{"namespace":"sdk","data_dir":root},
        "options":{"format":"json","fidelity":"reversible","compressors":["json_numeric_summary"],"mode":"observe"}});
    let preview = prepare_wire(&call);
    assert_eq!(preview["output"], source, "{preview}");
    assert!(preview["would_save"].as_u64().unwrap_or_default() > 0);
    assert!(!root.exists());
    call["options"]["mode"] = json!("optimize");
    call["options"]["target_tokens"] = json!(1);
    call["options"]["require_target"] = json!(true);
    let refused = prepare_wire(&call);
    assert_eq!(refused["error"]["code"], "unmet");
    assert!(!root.exists());
    call["options"]
        .as_object_mut()
        .unwrap()
        .remove("target_tokens");
    call["options"]["require_target"] = json!(false);
    let noncanonical = source.replacen("-1000003,", "-1.000003e6,", 1);
    call["input"]["text"] = json!(noncanonical);
    assert_eq!(prepare_wire(&call)["output"], noncanonical);
    call["options"]["fidelity"] = json!("lossless");
    call["input"]["text"] = json!(source);
    assert_eq!(prepare_wire(&call)["output"], source);
    assert!(!root.exists());
    call["options"]["fidelity"] = json!("reversible");
    call.as_object_mut().unwrap().remove("store");
    assert_eq!(prepare_wire(&call)["error"]["code"], "needs_store");
}

#[test]
fn numeric_summary_never_publishes_a_frame_beyond_restore_depth() {
    use serde_json::{Value, json};

    let root = std::env::temp_dir().join(format!(
        "tokenfold-sdk-numeric-depth-{}",
        std::process::id()
    ));
    let rows = json!(vec![123_456_789; 240]);
    let source = format!("{}{rows}{}", r#"{"x":"#.repeat(125), "}".repeat(125));
    assert!(serde_json::from_str::<Value>(&source).is_ok());
    let reply = prepare_wire(&json!({"input":{"kind":"text","text":source},
        "store":{"namespace":"sdk","data_dir":root},
        "options":{"format":"json","fidelity":"reversible","compressors":["json_numeric_summary"]}}));
    let wrote = root.exists();
    if wrote {
        std::fs::remove_dir_all(&root).unwrap();
    }
    assert_eq!(reply["changed"], false);
    assert_eq!(reply["output"], source);
    assert!(!wrote);
}

#[test]
fn numeric_summary_restore_rejects_incomplete_or_ambiguous_envelopes() {
    use serde_json::json;
    for wire in [
        r#"{"$tf_numeric_summary_v1":{"count":2,"min":1,"max":2}}"#,
        r#"{"$tf_numeric_summary_v1":null,"$tf_numeric_summary_v1":null}"#,
        r#"{"\u0024tf_numeric_summary_v1":{"count":0,"count":2}}"#,
    ] {
        assert_eq!(
            restore_wire(json!({"text":wire}))["error"]["code"],
            "bad_option",
            "{wire}"
        );
    }
}

#[test]
fn sdk_keeps_exact_bytes_already_in_the_clients_store() {
    use serde_json::json;
    use tokenfold_core::retrieval_store::RetrievalStore;

    let root =
        std::env::temp_dir().join(format!("tokenfold-sdk-stored-guard-{}", std::process::id()));
    let text = serde_json::to_string_pretty(&reversible_fixture()).unwrap();
    let store = RetrievalStore::filesystem(root.join("retrieve"));
    store.store(text.as_bytes(), "sdk", None).unwrap();
    let call = json!({"input":{"kind":"text","text":text},
        "store":{"namespace":"sdk","data_dir":root},
        "options":{"fidelity":"reversible","policy":{"keep_ratio":0.4}}});
    let kept = prepare_wire(&call);
    let mut other = call.clone();
    other["store"]["namespace"] = json!("other");
    other["options"]["mode"] = json!("observe");
    let preview = prepare_wire(&other);
    let mut hard = call;
    hard["options"]["target_tokens"] = json!(1);
    hard["options"]["require_target"] = json!(true);
    let refused = prepare_wire(&hard);
    std::fs::remove_dir_all(root).unwrap();
    assert!(
        kept["output"].as_str() == Some(&text),
        "a stored original was rewritten"
    );
    assert_eq!(kept["reason"], "stored_original");
    assert!(kept["receipt"]["retrieval"].is_null());
    assert!(preview["would_save"].as_u64().unwrap() > 0);
    assert_eq!(refused["error"]["code"], "unmet");
    assert!(refused.get("output").is_none());
}

#[test]
fn reversible_sdk_does_not_open_the_store_on_preview_refusal_or_secret() {
    use serde_json::json;

    let root =
        std::env::temp_dir().join(format!("tokenfold-sdk-unpublished-{}", std::process::id()));
    let original = reversible_fixture().to_string();
    let mut call = json!({"input": {"kind":"text","text": original},
        "store":{"namespace":"sdk","data_dir":root},
        "options":{"fidelity":"reversible","mode":"observe","policy":{"keep_ratio":0.4}}});
    let decision = prepare_wire(&call);
    assert_eq!(decision["output"], original, "{decision}");
    assert!(decision["would_save"].as_u64().unwrap() > 0);
    assert!(decision["receipt"]["retrieval"].is_null());
    assert!(!root.exists());

    call["options"]["mode"] = json!("optimize");
    call["options"]["require_target"] = json!(true);
    call["options"]["target_tokens"] = json!(1);
    let refused = prepare_wire(&call);
    assert_eq!(refused["error"]["code"], "unmet");
    assert!(refused["error"]["receipt"]["retrieval"].is_null());
    assert!(refused.get("output").is_none());
    assert!(!root.exists());

    let mut secret = reversible_fixture();
    secret["credential"] = json!(format!("ghp_{}", "A".repeat(36)));
    let secret = secret.to_string();
    call["input"]["text"] = json!(secret);
    call["options"]["require_target"] = json!(false);
    let screened = prepare_wire(&call);
    assert!(
        screened["output"].as_str() == Some(&secret),
        "secret unit was rewritten"
    );
    assert_eq!(screened["reason"], "secret_detected");
    assert!(!screened["receipt"].to_string().contains("ghp_"));
    assert!(!root.exists());
}

#[test]
fn reversible_sdk_waits_for_the_host_before_publishing() {
    use serde_json::{Value, json};
    use tokenfold_core::sdk::PrepareSession;

    let root =
        std::env::temp_dir().join(format!("tokenfold-sdk-host-publish-{}", std::process::id()));
    let original = reversible_fixture().to_string();
    let store = json!({"namespace":"sdk", "data_dir":root});
    let call = json!({"input":{"kind":"text","text":original},
        "store":store, "options":{"fidelity":"reversible","policy":{"keep_ratio":0.4}}});
    let count = |id, tokens| {
        json!({"candidate_id":id, "counter_id":"test", "tokens":tokens, "basis":"exact"})
            .to_string()
    };
    for result in [
        None,
        Some((3100, "counter_growth")),
        Some((3000, "no_verified_savings")),
        Some((1400, "")),
    ] {
        let mut session = PrepareSession::begin(&call.to_string(), "test").unwrap();
        let candidate: Value =
            serde_json::from_str(&session.step(&count(1, 3000)).unwrap()).unwrap();
        assert_eq!(candidate["purpose"], "candidate");
        assert!(candidate["payload"].as_str().unwrap().contains("$tf_ref"));
        assert!(!root.exists());
        let Some((after, reason)) = result else {
            continue;
        };
        session.step(&count(2, after)).unwrap();
        assert!(!root.exists());
        let decision: Value = serde_json::from_str(&session.finish().unwrap()).unwrap();
        if reason.is_empty() {
            assert!(
                decision["receipt"]["retrieval"]["marker_count"]
                    .as_u64()
                    .unwrap()
                    > 0
            );
            assert_eq!(
                restore_wire(json!({"text":decision["output"],"store":store}))["output"],
                original
            );
        } else {
            assert_eq!(decision["output"], original);
            assert_eq!(decision["reason"], reason);
            assert!(decision["receipt"]["retrieval"].is_null());
            assert!(!root.exists());
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reversible_sdk_keeps_inline_data_when_host_already_meets_target() {
    use serde_json::{Value, json};
    use tokenfold_core::sdk::PrepareSession;

    let root = std::env::temp_dir().join(format!(
        "tokenfold-sdk-host-already-fits-{}",
        std::process::id()
    ));
    let original = reversible_fixture().to_string();
    let call = json!({"input":{"kind":"text","text":original},
        "store":{"namespace":"sdk","data_dir":root},
        "options":{"fidelity":"reversible","target_tokens":1000,"require_target":true}});
    let mut session = PrepareSession::begin(&call.to_string(), "test").unwrap();
    let state: Value = serde_json::from_str(
        &session
            .step(r#"{"candidate_id":1,"counter_id":"test","tokens":999,"basis":"exact"}"#)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(state["action"], "done");
    let decision: Value = serde_json::from_str(&session.finish().unwrap()).unwrap();
    assert_eq!(decision["budget_status"], "met");
    assert_eq!(decision["reason"], "target_already_met");
    assert_eq!(decision["output"], original);
    assert!(!root.exists());
}

#[test]
fn reversible_sdk_recomputes_admission_when_the_store_cannot_publish() {
    use serde_json::{Value, json};
    use tokenfold_core::sdk::PrepareSession;

    let root = std::env::temp_dir().join(format!(
        "tokenfold-sdk-store-unavailable-{}",
        std::process::id()
    ));
    std::fs::write(&root, "not a directory").unwrap();
    let original = reversible_fixture().to_string();
    let mut call = json!({"input":{"kind":"text","text":original},
        "store":{"namespace":"sdk","data_dir":root},
        "options":{"fidelity":"reversible","policy":{"keep_ratio":0.4}}});
    let fallback = prepare_wire(&call);
    assert_eq!(fallback["output"], original);
    assert_eq!(fallback["reason"], "store_unavailable");
    assert!(fallback["receipt"]["retrieval"].is_null());
    assert_eq!(fallback["tokens_before"], fallback["tokens_after"]);

    call["options"]["target_tokens"] = json!(1600);
    call["options"]["require_target"] = json!(true);
    let mut session = PrepareSession::begin(&call.to_string(), "test").unwrap();
    session
        .step(r#"{"candidate_id":1,"counter_id":"test","tokens":3000,"basis":"exact"}"#)
        .unwrap();
    session
        .step(r#"{"candidate_id":2,"counter_id":"test","tokens":1500,"basis":"exact"}"#)
        .unwrap();
    let reply: Value = serde_json::from_str(&session.finish().unwrap()).unwrap();
    assert_eq!(reply["error"]["code"], "unmet");
    assert_eq!(
        reply["error"]["receipt"]["sdk_accounting"]["output"]["tokens"],
        3000
    );
    assert!(reply.get("output").is_none());
    assert!(reply["error"]["receipt"]["retrieval"].is_null());
    assert_eq!(std::fs::read_to_string(&root).unwrap(), "not a directory");
    std::fs::remove_file(root).unwrap();
}

#[test]
fn stepped_counter_admits_only_returned_bytes() {
    use tokenfold_core::sdk::PrepareSession;
    let wire = r#"{"input":{"kind":"text","text":"{ \"items\" : [ 1, 2, 3 ] }"},"options":{"target_tokens":5,"require_target":true}}"#;
    let mut session = PrepareSession::begin(wire, "custom:test").unwrap();
    let action: serde_json::Value = serde_json::from_str(&session.action().unwrap()).unwrap();
    assert_eq!(action["action"], "count");
    assert_eq!(action["purpose"], "original");
    assert_eq!(action["scope"], "rendered_text");
    assert_eq!(action["payload"], "{ \"items\" : [ 1, 2, 3 ] }");
    assert!(session.finish().is_err());
    assert!(
        session
            .step(r#"{"candidate_id":1,"counter_id":"different","tokens":12,"basis":"exact"}"#)
            .is_err()
    );
    let next = session
        .step(r#"{"candidate_id":1,"counter_id":"custom:test","tokens":12,"basis":"exact"}"#)
        .unwrap();
    let candidate: serde_json::Value = serde_json::from_str(&next).unwrap();
    assert_eq!(candidate["purpose"], "candidate");
    assert_eq!(candidate["payload"], r#"{"items":[1,2,3]}"#);
    let done = session
        .step(r#"{"candidate_id":2,"counter_id":"custom:test","tokens":4,"basis":"exact"}"#)
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&done).unwrap()["action"],
        "done"
    );
    let reply: serde_json::Value = serde_json::from_str(&session.finish().unwrap()).unwrap();
    assert_eq!(reply["output"], r#"{"items":[1,2,3]}"#);
    assert_eq!(reply["tokens_before"], 12);
    assert_eq!(reply["tokens_after"], 4);
    assert_eq!(
        reply["receipt"]["sdk_accounting"]["counter_id"],
        "custom:test"
    );
    assert!(session.finish().is_err());
}

#[test]
fn stepped_counts_cannot_publish_growth_unknowns_or_observed_previews() {
    use tokenfold_core::sdk::PrepareSession;
    let original = "{ \"items\" : [ 1, 2, 3 ] }";
    let call = |options: serde_json::Value| {
        serde_json::json!({"input":{"kind":"text","text":original},"options":options}).to_string()
    };
    let count = |id, tokens: Option<u64>, basis| {
        serde_json::json!({"candidate_id":id,"counter_id":"test-counter","tokens":tokens,"basis":basis}).to_string()
    };
    let result = |options, before: Option<u64>, after, basis| {
        let mut s = PrepareSession::begin(&call(options), "test-counter").unwrap();
        let next = s
            .step(&count(
                1,
                before,
                if before.is_some() {
                    "exact"
                } else {
                    "unavailable"
                },
            ))
            .unwrap();
        if serde_json::from_str::<serde_json::Value>(&next).unwrap()["action"] == "count" {
            s.step(&count(2, after, basis)).unwrap();
        }
        serde_json::from_str::<serde_json::Value>(&s.finish().unwrap()).unwrap()
    };
    for (after, basis, reason) in [
        (Some(13), "exact", "counter_growth"),
        (Some(4), "estimated", "counter_unverified"),
        (None, "unavailable", "counter_unverified"),
    ] {
        let reply = result(serde_json::json!({}), Some(12), after, basis);
        assert_eq!(reply["output"], original);
        assert_eq!(reply["reason"], reason);
        assert_eq!(reply["saved"], 0);
        assert_eq!(reply["tokens_after"], 12);
        assert!(reply["receipt"]["budget"].is_null());
    }
    let unknown = result(
        serde_json::json!({"target_tokens":5,"require_target":true}),
        None,
        None,
        "unavailable",
    );
    assert_eq!(unknown["error"]["code"], "unknown");
    assert!(unknown.get("output").is_none());
    assert!(unknown["error"]["receipt"]["sdk_accounting"]["output"]["tokens"].is_null());
    let observe = result(
        serde_json::json!({"mode":"observe"}),
        Some(12),
        Some(4),
        "exact",
    );
    assert_eq!(observe["output"], original);
    assert_eq!(observe["tokens_after"], 12);
    assert_eq!(observe["would_save"], 8);
    let hard = result(
        serde_json::json!({"mode":"observe","target_tokens":5,"require_target":true}),
        Some(12),
        Some(4),
        "exact",
    );
    assert_eq!(hard["error"]["code"], "unmet");
    assert!(hard.get("output").is_none());
    let expired = result(
        serde_json::json!({"policy":{"deadline_ms":0}}),
        Some(12),
        Some(4),
        "exact",
    );
    assert_eq!(expired["output"], original);
    assert_eq!(expired["reason"], "deadline");
}

#[test]
fn stepped_optimization_cannot_undo_mandatory_redaction() {
    use tokenfold_core::sdk::PrepareSession;
    let mut session = PrepareSession::begin(
        r#"{"input":{"kind":"text","text":"private sk-TESTONLY0123456789abcdefghijkl"}}"#,
        "test-counter",
    )
    .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&session.action().unwrap()).unwrap()["action"],
        "done"
    );
    let result = session.finish().unwrap();
    assert!(!result.contains("TESTONLY"));
    let reply: serde_json::Value = serde_json::from_str(&result).unwrap();
    assert_eq!(reply["error"]["code"], "secret_detected");
    assert!(reply.get("output").is_none());
}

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
fn an_estimate_never_produces_a_met_sdk_budget_receipt() {
    let raw = r#"{"model":"claude-sonnet-test","messages":[{"role":"user","content":"hello"}]}"#;
    for mode in ["optimize", "observe", "passthrough"] {
        for required in [false, true] {
            let reply = run(&serde_json::json!({
                "input":{"kind":"text","text":raw},
                "options":{"mode":mode,"target_tokens":4096,"require_target":required}
            })
            .to_string());
            let receipt = if required {
                assert_eq!(reply["error"]["code"], "unknown");
                assert!(reply.get("output").is_none());
                &reply["error"]["receipt"]
            } else {
                assert_eq!(reply["budget_status"], "unknown");
                &reply["receipt"]
            };
            assert_eq!(receipt["estimator"]["is_exact"], false);
            let budget = &receipt["budget"];
            assert!(budget["achieved_tokens"].as_u64().unwrap() < 4096);
            assert_eq!(
                budget["status"], "best_effort",
                "mode={mode}, required={required}"
            );
        }
    }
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

#[cfg(feature = "tiktoken")]
#[test]
fn cold_data_preparation_respects_native_admission() {
    use std::time::Instant;

    const CHILD: &str = "TOKENFOLD_TEST_SDK_COLD_CASE";
    let Ok(case) = std::env::var(CHILD) else {
        for case in ["optional", "hard", "mask", "invalid", "folded"] {
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "cold_data_preparation_respects_native_admission",
                    "--nocapture",
                ])
                .env(CHILD, case)
                .env_remove("TOKENFOLD_SDK_OFF")
                .output()
                .unwrap();
            assert!(
                child.status.success(),
                "{case}: {}\n{}",
                String::from_utf8_lossy(&child.stdout),
                String::from_utf8_lossy(&child.stderr)
            );
            print!("{}", String::from_utf8_lossy(&child.stdout));
        }
        return;
    };
    let raw = r#"{ "items": [1, 2] }"#;
    let text = match case.as_str() {
        "mask" => r#"{ "key": "sk-TESTONLY0123456789abcdefghijkl" }"#,
        "invalid" => r#"{ "items": [1,"#,
        "folded" => r#"{"__tf_dict__":["v"],"__tf_data__":[[0]]}"#,
        _ => raw,
    };
    let mut call = serde_json::json!({
        "input": {"kind": "text", "text": text},
        "options": {"format": "json", "policy": {"deadline_ms": 25}}
    });
    if case == "hard" {
        call["options"]["target_tokens"] = 1000.into();
        call["options"]["require_target"] = true.into();
    }
    if case == "folded" {
        call["options"]["representation"] = "folded".into();
    }
    let wire = call.to_string();
    let start = Instant::now();
    let reply = run(&wire);
    println!("standalone cold {case}: {:?}", start.elapsed());
    if case == "optional" {
        assert_eq!(reply["output"], raw, "cold optional admission: {reply}");
        assert_eq!(reply["reason"], "deadline");
        assert!(reply["tokens_before"].is_null());
        assert!(reply["tokens_after"].is_null());
        let _ = tokenfold_core::token_estimator::configured_estimator();
        // Check the prewarmed path without imposing a 25 ms CI latency target.
        call["options"]["policy"]["deadline_ms"] = 1000.into();
        let warm = run(&call.to_string());
        assert_eq!(
            warm["output"], r#"{"items":[1,2]}"#,
            "prewarmed optional preparation: {warm}"
        );
        assert_eq!(
            warm["exact"], true,
            "prewarmed optional preparation: {warm}"
        );
        return;
    }
    let code = match case.as_str() {
        "hard" => "unknown",
        "mask" => "busy",
        _ => "not_json",
    };
    assert_eq!(reply["error"]["code"], code);
    assert!(reply.get("output").is_none());
    assert!(!reply.to_string().contains("TESTONLY"));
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
    let reference = "0".repeat(64);
    let wire = serde_json::json!({"text":reference});
    let output = tokenfold_core::sdk::restore_json(&wire.to_string()).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&output).unwrap(),
        serde_json::json!({"output":reference})
    );
}
