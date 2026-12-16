//! Independent wire expectations: only the template's UNIT may differ.
use serde_json::{Value, json};
use tokenfold_adapters::{
    AdapterFormat,
    observation::{
        Disposition, ObservationPolicy, compress_gemini_observations_with_receipts,
        compress_observations_with_receipts,
    },
};
use tokenfold_core::retrieval_store::hex_sha256;
use tokenfold_core::token_estimator::configured_estimator;
use tokenfold_core::{CompressionPolicy, Representation};

struct Fixture {
    format: AdapterFormat,
    template: &'static str,
    unit_path: &'static str,
    route: &'static str,
    object: bool,
}

const FIXTURES: [Fixture; 4] = [
    Fixture {
        format: AdapterFormat::OpenAiChat,
        template: r#"{
          "messages":[{"role":"user","content":"Keep  this"},
            {"role":"assistant","content":null,"reasoning_content":"think\/\u0061",
             "tool_calls":[{"id":"CALL_ID","type":"function",
               "function":{"name":"queue","arguments":"{ \"z\": 1e+02 }"}}]},
            {"role":"tool","tool_call_id":"RESULT_ID","content":UNIT}],
          "model":"fixture", "metadata":{ "sequence": [3, 2, 1] }
        }"#,
        unit_path: "/messages/2/content",
        route: "/v1/chat/completions",
        object: false,
    },
    Fixture {
        format: AdapterFormat::AnthropicMessages,
        template: r#"{
          "model":"fixture","max_tokens":256,
          "system":[{"type":"text","text":"Keep  this","cache_control":{ "type": "ephemeral" }}],
          "messages":[{"role":"user","content":"Check the queue."},
            {"role":"assistant","content":[
              {"type":"thinking","thinking":"think\/\u0061","signature":"sig\/\u0062"},
              {"type":"redacted_thinking","data":"opaque\/\u0063"},
              {"type":"tool_use","id":"CALL_ID","name":"queue","input":{ "z": 1e+02 }}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"RESULT_ID","content":[
              {"type":"text","text":UNIT}],"cache_control":{ "type": "ephemeral" }},
              {"type":"text","text":"Keep  this"}]}]
        }"#,
        unit_path: "/messages/2/content/0/content/0/text",
        route: "/v1/messages",
        object: false,
    },
    Fixture {
        format: AdapterFormat::OpenAiResponses,
        template: r#"{
          "model":"fixture", "instructions":"Keep  this", "input":[
            {"type":"reasoning","id":"rs_opaque","encrypted_content":"keep\/\u0061"},
            {"type":"function_call","call_id":"CALL_ID","name":"queue","arguments":"{ \"z\": 1e+02 }"},
            {"type":"function_call_output","call_id":"RESULT_ID","output":[
              {"type":"input_text","text":UNIT},
              {"type":"input_file","file_id":"file_opaque"}]},
            {"type":"message","role":"user","content":"Keep  this"}
          ]
        }"#,
        unit_path: "/input/2/output/0/text",
        route: "/v1/responses",
        object: false,
    },
    Fixture {
        format: AdapterFormat::GeminiGenerateContent,
        template: r#"{
          "contents":[{"role":"user","parts":[{"text":"Check the queue."}]},
            {"role":"model","parts":[{"text":"think\/\u0061","thought":true},
              {"functionCall":{"id":"CALL_ID","name":"queue","args":{ "z": 1e+02 }},
               "thoughtSignature":"sig\/\u0062"}]},
            {"role":"user","parts":[{"functionResponse":{
              "id":"RESULT_ID","name":"queue","response":UNIT}},
              {"text":"Keep  this"}]}],
          "cachedContent":"cachedContents\/opaque"
        }"#,
        unit_path: "/contents/2/parts/0/functionResponse/response",
        route: "/v1beta/models/{model}:generateContent",
        object: true,
    },
];

fn enabled() -> ObservationPolicy {
    ObservationPolicy {
        enabled: true,
        min_content_tokens: 0,
    }
}

fn lossless() -> CompressionPolicy {
    CompressionPolicy::builder()
        .representation(Representation::Json)
        .build()
        .unwrap()
}

#[test]
fn chat_tool_text_parts_preserve_wire_boundaries_and_commit_emitted_text() {
    use std::time::{Duration, Instant};
    use tokenfold_adapters::session::SessionLedger;

    let fixture = &FIXTURES[0];
    let original = fixture.wire(r#"{   "state": [ 1, 2, 3 ]   }"#);
    let minified = fixture.wire(r#"{"state":[1,2,3]}"#);
    let suffix = r#", {"type":"text","text":"keep this note \/ \u96ea", "vendor":{"z":1}}]"#;
    let parts = format!(r#"[{{ "type": "text", "text": {original} }}{suffix}"#);
    let body = fixture.render("a", "a", &parts);
    let expected = body.replacen(&original, &minified, 1);
    let ledger = SessionLedger::new(Duration::from_secs(60), 8);
    let session = Some((&ledger, Some("parts")));
    let report = compress_observations_with_receipts(
        fixture.format,
        body.as_bytes(),
        &enabled(),
        &lossless(),
        session,
    )
    .unwrap();
    assert_eq!(report.outcome.disposition, Disposition::Compressed);
    assert_eq!(report.outcome.bytes, expected.as_bytes());
    assert_eq!(report.units.len(), 1);
    assert_eq!(report.units[0].path, "/messages/2/content/0/text");
    assert_eq!(
        report.units[0].lossless_proof.as_deref(),
        Some("json_whitespace_only")
    );
    assert!(ledger.is_committed(Some("parts"), r#"{"state":[1,2,3]}"#, Instant::now()));
    let replay = compress_observations_with_receipts(
        fixture.format,
        expected.as_bytes(),
        &enabled(),
        &lossless(),
        session,
    )
    .unwrap();
    assert_eq!(replay.outcome.bytes, expected.as_bytes());
    assert!(replay.units.is_empty());
    let native = native_request("openai_chat", &body, json!({}));
    assert_eq!(native["output"], expected);

    for refused in [
        r#", {"type":"text","text":false}]"#,
        r#", {"type":"text","text":"a","te\u0078t":"b"}]"#,
        r#", {"type":"input_audio","text":"not text content"}]"#,
        r#", {"type":"text","text":"cached","prompt_cache_breakpoint":{"mode":"explicit"}}]"#,
    ] {
        let body = fixture.render("a", "a", &parts.replace(suffix, refused));
        let report = compress_observations_with_receipts(
            fixture.format,
            body.as_bytes(),
            &enabled(),
            &lossless(),
            None,
        )
        .unwrap();
        assert_eq!(report.outcome.bytes, body.as_bytes(), "{refused}");
        assert!(report.units.is_empty(), "{refused}");
    }
}

#[test]
fn chat_tool_build_logs_use_the_exact_text_inverse_without_retrieval() {
    let fixture = &FIXTURES[0];
    let log = (0..14)
        .map(|row| {
            format!(
                "   Compiling example_project_with_a_long_repeating_dependency_{row} v0.2.0\r\n"
            )
        })
        .collect::<String>();
    assert_eq!(
        tokenfold_core::router::detect(log.as_bytes()),
        tokenfold_core::router::ContentKind::BuildLog
    );
    let original = fixture.wire(&log);
    let body = fixture.render("a", "a", &original);
    let report = compress_observations_with_receipts(
        fixture.format,
        body.as_bytes(),
        &enabled(),
        &lossless(),
        None,
    )
    .unwrap();
    assert_eq!(report.outcome.disposition, Disposition::Compressed);
    assert_eq!(report.units[0].kind, "build_log");
    assert_eq!(
        report.units[0].lossless_proof.as_deref(),
        Some("text_roundtrip")
    );
    let value: Value = serde_json::from_slice(&report.outcome.bytes).unwrap();
    let folded = value.pointer(fixture.unit_path).unwrap().as_str().unwrap();
    assert_eq!(
        tokenfold_core::decode(folded.as_bytes(), tokenfold_core::DecodeFormat::Text).unwrap(),
        log.as_bytes()
    );
    assert_eq!(
        report.outcome.bytes,
        body.replacen(&original, &fixture.wire(folded), 1)
            .as_bytes()
    );
    let root = std::env::temp_dir().join(format!(
        "tokenfold-chat-log-reversible-{}",
        std::process::id()
    ));
    let catalog = retrieve_catalog("openai_chat");
    let body = catalog_prefix(&body, &catalog);
    let store = json!({"namespace":"sdk","data_dir":root});
    let native = native_wire(&reversible_wire("openai_chat", &body, &store));
    assert_eq!(
        native["output"],
        catalog_prefix(
            std::str::from_utf8(&report.outcome.bytes).unwrap(),
            &catalog
        ),
        "{native}"
    );
    assert!(native["receipt"]["retrieval"].is_null());
    assert!(!root.join("sdk").exists());
}

#[test]
fn chat_tool_text_parts_keep_inline_json_and_count_one_edited_result() {
    let fixture = &FIXTURES[0];
    let first = fixture.wire(r#"{   "state": [ 1, 2, 3 ]   }"#);
    let compact = fixture.wire(r#"{"untouched":true}"#);
    let last = fixture.wire(r#"{   "items": [ 4, 5, 6 ]   }"#);
    let parts = format!(
        r#"[{{"type":"text","text":{first}}},{{"type":"text","text":{compact}}},{{"type":"text","text":{last}}}]"#
    );
    let body = fixture.render("a", "a", &parts);
    let expected = body
        .replacen(&first, &fixture.wire(r#"{"state":[1,2,3]}"#), 1)
        .replacen(&last, &fixture.wire(r#"{"items":[4,5,6]}"#), 1);
    for min_content_tokens in [0, 6] {
        let report = compress_observations_with_receipts(
            fixture.format,
            body.as_bytes(),
            &ObservationPolicy {
                enabled: true,
                min_content_tokens,
            },
            &lossless(),
            None,
        )
        .unwrap();
        assert_eq!(report.outcome.bytes, expected.as_bytes());
        assert_eq!(report.outcome.compressed_results, 1);
        assert_eq!(
            report
                .units
                .iter()
                .filter(|unit| unit.lossless_proof.is_some())
                .count(),
            2
        );
    }
}

#[test]
fn chat_tool_text_parts_prioritize_verified_edits_over_inline_notes() {
    use std::time::{Duration, Instant};
    use tokenfold_adapters::session::SessionLedger;

    let fixture = &FIXTURES[0];
    let mut parts: Vec<_> = (0..256)
        .map(|index| json!({"type":"text","text":format!("unmodified note {index}")}))
        .collect();
    parts.push(json!({"type":"text","text":r#"{   "state": [ 1, 2, 3 ]   }"#}));
    let body = fixture.render("a", "a", &serde_json::to_string(&parts).unwrap());
    let ledger = SessionLedger::new(Duration::from_secs(60), 8);
    let report = compress_observations_with_receipts(
        fixture.format,
        body.as_bytes(),
        &enabled(),
        &lossless(),
        Some((&ledger, Some("parts"))),
    )
    .unwrap();
    assert_eq!(report.outcome.disposition, Disposition::Compressed);
    assert!(ledger.is_committed(Some("parts"), r#"{"state":[1,2,3]}"#, Instant::now()));
}

fn native_request(protocol: &str, request: &str, options: Value) -> Value {
    let wire = json!({"protocol":protocol,"request":request,"options":options});
    serde_json::from_str(&tokenfold_adapters::sdk::prepare_request_json(&wire.to_string()).unwrap())
        .unwrap()
}

#[test]
fn sdk_preserves_unsafe_number_units_and_still_prepares_unrelated_tool_results() {
    let unsafe_text = r#"{ "id" : 18446744073709551616, "samples" : [ 1, 2, 3 ] }"#;
    let safe_text = r#"{ "rows" : [ 1, 2, 3, 4, 5 ] }"#;
    let messages = json!([
        {"role":"assistant","tool_calls":[{"id":"before","function":{"name":"lookup"}}]},
        {"role":"tool","tool_call_id":"before","content":unsafe_text},
        {"role":"assistant","tool_calls":[{"id":"after","function":{"name":"lookup"}}]},
        {"role":"tool","tool_call_id":"after","content":safe_text},
    ]);
    let request = json!({"model":"gpt-4o","messages":messages}).to_string();
    let result = native_request("openai_chat", &request, json!({"representation":"json"}));
    let output: Value = serde_json::from_str(result["output"].as_str().unwrap()).unwrap();
    assert_eq!(output["messages"][1]["content"], unsafe_text);
    assert_eq!(output["messages"][3]["content"], r#"{"rows":[1,2,3,4,5]}"#);
    assert_eq!(
        result["receipt"]["units"][0]["skip_reason"],
        "unsafe_number"
    );

    let only = json!({"model":"gpt-4o","messages":messages.as_array().unwrap()[..2]}).to_string();
    let kept = native_request("openai_chat", &only, json!({}));
    assert_eq!(kept["output"], only);
    assert_eq!(kept["reason"], "unsafe_number");
    assert_eq!(kept["receipt"]["units"][0]["skip_reason"], "unsafe_number");

    let huge = only.replace("18446744073709551616", &"9".repeat(400));
    let kept = native_request("openai_chat", &huge, json!({}));
    assert_eq!(kept["output"], huge);
    assert_eq!(kept["reason"], "unsafe_number");
    assert_eq!(kept["receipt"]["units"][0]["skip_reason"], "unsafe_number");
}

fn retrieve_catalog(protocol: &str) -> String {
    let tool = tokenfold_adapters::sdk::retrieve_tool_json(protocol).unwrap();
    format!(r#"[ {tool} ]"#)
}

fn wrapper_wire(
    client: &tokenfold_adapters::sdk::SdkClient,
    request: &str,
    options: Value,
) -> Value {
    let call = json!({"protocol":"anthropic_messages","request":request,"options":options});
    serde_json::from_str(
        &tokenfold_adapters::sdk::client_prepare_wrapper_json(client, &call.to_string()).unwrap(),
    )
    .unwrap()
}

#[test]
fn saved_cost_uses_wire_model_not_the_counting_override() {
    use tokenfold_adapters::sdk::{SdkClient, client_prepare_request_json};
    let client = SdkClient::open("{}").unwrap();
    let source = format!(r#"{{ "items" : [ {} ] }}"#, vec!["  123   "; 60].join(", "));
    let request = FIXTURES[0].render("call", "call", &FIXTURES[0].wire(&source));
    for model in ["gpt-4o", "unpriced"] {
        let wire = json!({"protocol":"openai_chat", "request":request.replace("fixture",model),
                          "options":{"model":"gpt-4.1"}});
        let reply: Value =
            serde_json::from_str(&client_prepare_request_json(&client, &wire.to_string()).unwrap())
                .unwrap();
        let saved = reply["saved"].as_u64().unwrap();
        assert!(saved > 0, "{reply}");
        let stats: Value = serde_json::from_str(&client.stats_json().unwrap()).unwrap();
        if model == "gpt-4o" {
            assert_eq!(stats["saved_cost"], (saved * 2500) as f64 / 1e9);
            assert_eq!(stats["saved_cost_basis"], "estimated");
        } else {
            assert!(stats["saved_cost"].is_null());
            assert!(stats["saved_cost_basis"].is_null());
        }
    }
}

#[test]
fn wrapper_projects_only_committed_tool_text_paths() {
    let _ = configured_estimator().count_bytes(b"prewarm");
    let client = tokenfold_adapters::sdk::SdkClient::open(
        r#"{"defaults":{"target_tokens":1,"require_target":true,"format":"text"}}"#,
    )
    .unwrap();
    let request = FIXTURES[1]
        .template
        .replace("CALL_ID", "tool-id")
        .replace("RESULT_ID", "tool-id")
        .replace("UNIT", r#""{ \"rows\" : [ 1, 2, 3, 4, 5 ] }""#);
    let options = json!({"policy":{"deadline_ms":3000}});
    let reply = wrapper_wire(&client, &request, options.clone());
    assert_eq!(
        reply["patches"],
        json!([{
            "path":"/messages/2/content/0/content/0/text", "text":"{\"rows\":[1,2,3,4,5]}"
        }]),
        "{reply}"
    );
    assert!(reply.get("output").is_none());
    assert_eq!(reply["receipt"]["units"][0]["role"], "tool");
    assert_eq!(
        reply["receipt"]["sdk_accounting"]["counter_id"],
        "tokenfold:wrapper-skeleton"
    );
    assert_eq!(
        reply["receipt"]["sdk_accounting"]["target_tokens"],
        Value::Null
    );
    assert!(!reply.to_string().contains("opaque"));
    let mut observe = options.clone();
    observe["mode"] = json!("observe");
    let observed = wrapper_wire(&client, &request, observe);
    assert_eq!(observed["patches"], json!([]));
    assert_eq!(observed["reason"], "observed");
    let no_op = request.replace(r#"{ \"rows\" : [ 1, 2, 3, 4, 5 ] }"#, "already plain text");
    let kept = wrapper_wire(&client, &no_op, options);
    assert_eq!(kept["patches"], json!([]));
    assert!(!kept["reason"].is_null());
    let stats: Value = serde_json::from_str(&client.stats_json().unwrap()).unwrap();
    assert_eq!(stats["calls"], 3);
    assert_eq!(stats["changed"], 1);
}

#[test]
fn wrapper_warns_only_for_linked_malformed_tool_json_and_preserves_independent_patches() {
    let _ = configured_estimator().count_bytes(b"prewarm");
    let client = tokenfold_adapters::sdk::SdkClient::open("{}").unwrap();
    let compact = r#"{"rows":[1,2,3,4,5]}"#;
    let valid = r#"{ "rows" : [ 1, 2, 3, 4, 5 ] }"#;
    let truncated = r#"{"private tool content":[1,2,"#;
    let cases = [
        (truncated, true, true),
        (r#"{"private tool content":bad}"#, true, true),
        ("[INFO] ordinary text", true, false),
        ("{\"first\":1}\n{\"second\":2}", true, false),
        (r#"{"duplicate":0,"duplicate":1}"#, true, false),
        (truncated, false, false),
    ];
    for (protocol, key, path) in [
        ("openai_chat", "messages", "/messages/3/content"),
        (
            "anthropic_messages",
            "messages",
            "/messages/3/content/0/content",
        ),
        ("openai_responses", "input", "/input/3/output"),
    ] {
        for (text, linked, invalid) in cases {
            let first_result = if linked { "first" } else { "orphan" };
            let items: Vec<_> = [("first", first_result, text), ("second", "second", valid)]
                .into_iter()
                .flat_map(|(id, result_id, text)| match protocol {
                    "openai_chat" => [
                        json!({"role":"assistant","tool_calls":[{"id":id,"type":"function","function":{"name":"lookup","arguments":"{}"}}]}),
                        json!({"role":"tool","tool_call_id":result_id,"content":text}),
                    ],
                    "anthropic_messages" => [
                        json!({"role":"assistant","content":[{"type":"tool_use","id":id,"name":"lookup","input":{}}]}),
                        json!({"role":"user","content":[{"type":"tool_result","tool_use_id":result_id,"content":text}]}),
                    ],
                    _ => [
                        json!({"type":"function_call","call_id":id,"name":"lookup","arguments":"{}"}),
                        json!({"type":"function_call_output","call_id":result_id,"output":text}),
                    ],
                })
                .collect();
            let request = json!({"model":"fixture", key:items}).to_string();
            let call = json!({"protocol":protocol,"request":request,
                              "options":{"policy":{"deadline_ms":3000}}});
            let wire =
                tokenfold_adapters::sdk::client_prepare_wrapper_json(&client, &call.to_string())
                    .unwrap();
            let reply: Value = serde_json::from_str(&wire).unwrap();
            let patches = if !linked && protocol == "openai_responses" {
                json!([]) // An unresolved result refuses local Responses selection.
            } else {
                json!([{"path":path,"text":compact}])
            };
            assert_eq!(reply["patches"], patches, "{protocol}: {reply}");
            let warnings: Vec<_> = reply["receipt"]["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|warning| {
                    warning["message"]
                        .as_str()
                        .is_some_and(|message| message.contains("invalid_json"))
                })
                .collect();
            assert_eq!(warnings.len(), usize::from(invalid), "{protocol}: {reply}");
            if invalid {
                assert_eq!(
                    *warnings[0],
                    json!({"code":"safety_downgrade","severity":"warn","transform":null,
                     "message":"Kept malformed JSON tool-result text unchanged (invalid_json)."})
                );
            }
            assert!(!wire.contains("private tool content"));
        }
    }
}

#[test]
fn malformed_tool_json_diagnosis_distinguishes_expiry_inside_the_document() {
    use tokenfold_core::safety::parse_unambiguous_tool_json_checked;

    let text = format!(r#"{{"value":"{}"#, "x".repeat(3 * 4096));
    let mut polls = 0;
    let mut invalid = false;
    let parsed = parse_unambiguous_tool_json_checked(
        text.as_bytes(),
        || {
            polls += 1;
            polls >= 2
        },
        &mut invalid,
    );
    assert!(parsed.unwrap().is_none());
    assert!(!invalid);

    let parsed = parse_unambiguous_tool_json_checked(text.as_bytes(), || false, &mut invalid);
    assert!(parsed.unwrap_err().is_eof());
    assert!(invalid);
}

#[test]
fn wrapper_rejects_explicit_non_wrapper_options_before_touching_requests() {
    let client = tokenfold_adapters::sdk::SdkClient::open("{}").unwrap();
    for (options, code) in [
        (json!({"target_tokens":100}), "bad_option"),
        (json!({"require_target":false}), "bad_option"),
        (json!({"format":"json"}), "bad_option"),
        (json!({"select":false}), "bad_option"),
        (json!({"policy":{"include_user":true}}), "bad_option"),
        (json!({"fidelity":"reversible"}), "needs_store"),
    ] {
        let checked: Value = serde_json::from_str(
            &client
                .validate_wrapper_options_json(&json!({"options":options}).to_string())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(checked["error"]["code"], code, "{options}");
        let result = wrapper_wire(&client, "not parsed as a request", options);
        assert_eq!(result["error"]["code"], code);
        assert!(result.get("patches").is_none());
    }
    let checked: Value = serde_json::from_str(
        &client
            .validate_wrapper_options_json(r#"{"options":{"policy":{"deadline_ms":25}}}"#)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(checked, json!({"valid":true}));
}

#[test]
fn native_retrieval_tool_definitions_match_shared_fixtures() {
    let fixtures: Vec<Value> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/sdk-prepare/retrieval-tools.json"
    ))
    .unwrap();
    for fixture in fixtures {
        let protocol = fixture["protocol"].as_str().unwrap();
        let definition = tokenfold_adapters::sdk::retrieve_tool_json(protocol);
        let value = definition
            .as_deref()
            .map(serde_json::from_str::<Value>)
            .transpose()
            .unwrap();
        assert_eq!(
            value.unwrap_or(Value::Null),
            fixture["expected"],
            "{protocol}"
        );
    }
}

fn catalog_prefix(body: &str, catalog: &str) -> String {
    format!("{{\"tools\":{catalog},{}", body.strip_prefix('{').unwrap())
}

fn reversible_rows() -> Value {
    json!({"rows": (0..20).map(|id| json!({
        "id": u64::MAX - id,
        "detail": "Keep this complete original tool record in the evidence store. ".repeat(12)
    })).collect::<Vec<_>>()})
}

fn reversible_wire(protocol: &str, request: &str, store: &Value) -> Value {
    json!({"protocol":protocol,"request":request,"store":store,
        "options":{"fidelity":"reversible","policy":{"keep_ratio":0.4}}})
}

fn native_wire(wire: &Value) -> Value {
    serde_json::from_str(&tokenfold_adapters::sdk::prepare_request_json(&wire.to_string()).unwrap())
        .unwrap()
}

#[test]
fn proxy_retrieval_tool_is_part_of_the_admitted_reversible_wire_candidate() {
    use std::time::Instant;
    use tokenfold_adapters::{
        observation::{plan_reversible_forwarding, plan_reversible_forwarding_with_provenance},
        tools::retrieve_tool,
    };
    use tokenfold_core::{Fidelity, budget::PruningPolicy};

    let root =
        std::env::temp_dir().join(format!("tokenfold-proxy-tool-plan-{}", std::process::id()));
    let policy = CompressionPolicy::builder()
        .fidelity(Fidelity::Reversible)
        .representation(Representation::Json)
        .retrieval_store_path(Some(root.clone()))
        .pruning(PruningPolicy {
            keep_ratio: Some(0.4),
            preserve_paths: Vec::new(),
            retrieval_store: None,
            retrieval_namespace: None,
        })
        .build()
        .unwrap();
    let original = reversible_rows().to_string();

    let plan = |format, input: &str| {
        plan_reversible_forwarding_with_provenance(
            format,
            input.as_bytes(),
            &policy,
            &ObservationPolicy {
                enabled: true,
                min_content_tokens: 0,
            },
            None,
            Instant::now(),
        )
        .unwrap_or_else(|_| panic!("failed to plan {format:?}"))
    };
    for (index, fixture) in FIXTURES[..3].iter().enumerate() {
        let body = fixture.render("queue-1", "queue-1", &fixture.wire(&original));
        let prefix_catalog =
            r#"[ {"name":"queue","description":"keep  this","input_schema":{"type":"object"}} ]"#;
        let body = if index == 1 {
            catalog_prefix(&body, prefix_catalog)
        } else {
            body
        };
        let (prepared, injected) = plan(fixture.format, &body);
        assert!(injected);
        assert!(
            !prepared.originals.is_empty(),
            "{:?}: {:?}, {:?}",
            fixture.format,
            prepared.reason,
            prepared.units,
        );
        let (bytes, tokens) = prepared.candidate.unwrap();
        assert!(bytes.len() <= body.len());
        assert!(tokens <= prepared.original_tokens.unwrap());
        let text = std::str::from_utf8(&bytes).unwrap();
        let parsed: Value = serde_json::from_str(text).unwrap();
        let tool = retrieve_tool(fixture.format).unwrap();
        assert_eq!(parsed["tools"].as_array().unwrap().last(), Some(&tool));
        let marked = parsed.pointer(fixture.unit_path).unwrap().as_str().unwrap();
        assert!(marked.contains("$tf_ref"));
        let declare = |request: &str| {
            if index == 1 {
                catalog_prefix(
                    request,
                    &format!("{},{tool}]", prefix_catalog.strip_suffix(']').unwrap()),
                )
            } else {
                format!(
                    "{},\"tools\":[{tool}]}}",
                    request.strip_suffix('}').unwrap()
                )
            }
        };
        let expected = fixture.render("queue-1", "queue-1", &fixture.wire(marked));
        assert_eq!(text, declare(&expected), "{:?}", fixture.format);
        assert!(!root.exists(), "planning published an original");

        let alias = tool.to_string().replace(
            "\"tokenfold_retrieve\"",
            "\"mcp__tokenfold__tokenfold_retrieve\"",
        );
        let original_wire = fixture.render("queue-1", "queue-1", &fixture.wire(&original));
        // Identical forwarded bytes and planned originals do not prove the proxy owns the tool.
        let (declared, injected) = plan(fixture.format, &declare(&original_wire));
        assert!(!injected);
        assert_eq!(
            declared.candidate,
            Some((bytes, tokens)),
            "{:?}",
            fixture.format
        );
        assert_eq!(
            declared.originals, prepared.originals,
            "{:?}",
            fixture.format
        );
        let aliased = catalog_prefix(&original_wire, &format!("[{alias}]"));
        let forced = catalog_prefix(&original_wire, r#"[],"tool_choice":"none""#);
        let small = fixture.render(
            "queue-1",
            "queue-1",
            &fixture.wire(r#"{ "rows": [ 1, 2 ] }"#),
        );
        let mut inline = vec![aliased, forced, small];
        if fixture.format == AdapterFormat::OpenAiResponses {
            inline.push(catalog_prefix(
                &original_wire,
                &json!([{"type":"namespace","name":"mcp__tokenfold","tools":[tool]}]).to_string(),
            ));
        }
        for input in inline {
            let (refused, injected) = plan(fixture.format, &input);
            assert!(!injected);
            assert!(refused.originals.is_empty(), "{:?}", fixture.format);
            if let Some((bytes, _)) = refused.candidate {
                let before: Value = serde_json::from_str(&input).unwrap();
                let after: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(after.get("tools"), before.get("tools"));
            }
        }
    }

    let fixture = &FIXTURES[0];
    let marginal = json!({"rows": (0..5).map(|id| json!({
        "id":id, "detail":"marginal original detail ".repeat(19)
    })).collect::<Vec<_>>()})
    .to_string();
    let raw = fixture.render("queue-1", "queue-1", &fixture.wire(&marginal));
    let (staged, injected) = plan(fixture.format, &raw);
    assert!(!injected);
    assert_eq!(staged.reason, Some("retrieve_tool_overhead"));
    assert!(staged.candidate.is_none() && staged.originals.is_empty());
    assert!(
        !root.exists(),
        "an admitted or rejected plan published an original"
    );
    let mut timed = policy;
    timed.deadline_ms = Some(1);
    let spent = plan_reversible_forwarding(
        fixture.format,
        raw.as_bytes(),
        &timed,
        Instant::now() - std::time::Duration::from_secs(1),
    )
    .unwrap_or_else(|_| panic!("failed to check retrieval deadline"));
    assert_eq!(spent.reason, Some("deadline"));
    assert!(spent.candidate.is_none() && spent.originals.is_empty());
    assert!(!root.exists(), "planning published an original");
}

#[test]
fn proxy_reversible_replay_preserves_marked_history_and_retrieval_results() {
    use std::time::Instant;
    use tokenfold_adapters::{observation::plan_reversible_forwarding, tools::retrieve_tool};
    use tokenfold_core::{Fidelity, budget::PruningPolicy};

    let format = AdapterFormat::OpenAiChat;
    let policy = CompressionPolicy::builder()
        .fidelity(Fidelity::Reversible)
        .representation(Representation::Json)
        .pruning(PruningPolicy {
            keep_ratio: Some(0.4),
            preserve_paths: Vec::new(),
            retrieval_store: None,
            retrieval_namespace: None,
        })
        .build()
        .unwrap();
    let history = format!(
        r#"{{ "rows" : [ {{ "\u0024tf_ref" : {{ "hash" : "{}", "namespace": "default" }} }} ] }}"#,
        "a".repeat(64)
    );
    let restored = r#"{ "restored" : [1,  2,  3] }"#;
    let latest = reversible_rows().to_string();
    let wire = json!({
        "model":"gpt-4o","tools":[retrieve_tool(format).unwrap()],
        "messages":[
            {"role":"assistant","tool_calls":[{"id":"old","type":"function","function":{"name":"queue","arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"old","content":history},
            {"role":"assistant","tool_calls":[{"id":"lookup","type":"function","function":{"name":"mcp__tokenfold__tokenfold_retrieve","arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"lookup","content":restored},
            {"role":"assistant","tool_calls":[{"id":"fresh","type":"function","function":{"name":"queue","arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"fresh","content":latest}
        ]
    });
    let body = wire.to_string();
    let plan = plan_reversible_forwarding(format, body.as_bytes(), &policy, Instant::now())
        .unwrap_or_else(|_| panic!("failed to plan replay"));
    assert!(
        !plan.originals.is_empty(),
        "fresh result did not produce markers"
    );
    let (bytes, _) = plan.candidate.unwrap();
    let sent: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        sent["messages"][1]["content"], history,
        "replayed marker content changed"
    );
    assert_eq!(
        sent["messages"][3]["content"], restored,
        "retrieval response changed"
    );
    assert_eq!(sent["tools"], wire["tools"]);
    let remainder = sent["messages"][5]["content"].as_str().unwrap();
    assert!(remainder.contains("$tf_ref"));
    let raw_history = serde_json::to_string(&history).unwrap();
    assert!(std::str::from_utf8(&bytes).unwrap().contains(&raw_history));
}

#[test]
fn proxy_rejects_unusable_client_retrieval_schema_without_adding_another_tool() {
    use std::time::Instant;
    use tokenfold_adapters::{observation::plan_reversible_forwarding, tools::retrieve_tool};
    use tokenfold_core::{Fidelity, budget::PruningPolicy};

    let fixture = &FIXTURES[0];
    let policy = CompressionPolicy::builder()
        .fidelity(Fidelity::Reversible)
        .representation(Representation::Json)
        .pruning(PruningPolicy {
            keep_ratio: Some(0.4),
            preserve_paths: Vec::new(),
            retrieval_store: None,
            retrieval_namespace: None,
        })
        .build()
        .unwrap();
    let mut tool = retrieve_tool(fixture.format).unwrap();
    tool["function"]["parameters"]["required"] = json!(["account_pin"]);
    tool["function"]["parameters"]["properties"]["account_pin"] = json!({"type":"integer"});
    let wire = catalog_prefix(
        &fixture.render(
            "queue-1",
            "queue-1",
            &fixture.wire(&reversible_rows().to_string()),
        ),
        &json!([tool]).to_string(),
    );
    let plan = plan_reversible_forwarding(fixture.format, wire.as_bytes(), &policy, Instant::now())
        .unwrap_or_else(|_| panic!("failed to plan with client catalog"));
    assert!(
        plan.originals.is_empty(),
        "an unusable tool admitted new references"
    );
    assert!(
        plan.candidate.is_none(),
        "catalog or result was unexpectedly rewritten"
    );
}

#[test]
fn reversible_request_requires_an_available_app_tool() {
    let root = std::env::temp_dir().join(format!(
        "tokenfold-sdk-no-retrieve-tool-{}",
        std::process::id()
    ));
    let store = json!({"data_dir":root});
    let protocol = "openai_chat";
    let fixture = &FIXTURES[0];
    let original = fixture.render(
        "queue-1",
        "queue-1",
        &fixture.wire(r#"{ "rows" : [ 1, 2 ] }"#),
    );
    let compact = fixture.render("queue-1", "queue-1", &fixture.wire(r#"{"rows":[1,2]}"#));
    let wrong_shape = r#"[ {"type":"function","name":"tokenfold_retrieve"} ]"#;
    let disabled_catalog = format!("{},\"tool_choice\":\"none\"", retrieve_catalog(protocol));
    for (body, expected) in [
        (original.clone(), compact.clone()),
        (
            catalog_prefix(&original, wrong_shape),
            catalog_prefix(&compact, wrong_shape),
        ),
        (
            catalog_prefix(&original, &disabled_catalog),
            catalog_prefix(&compact, &disabled_catalog),
        ),
    ] {
        let reply = native_wire(&reversible_wire(protocol, &body, &store));
        assert_eq!(reply["reason"], "no_retrieve_tool", "{reply}");
        assert_eq!(reply["output"], expected);
        assert!(reply["receipt"]["retrieval"].is_null());
        assert!(!root.exists());
    }
}

#[test]
fn reversible_sdk_refuses_a_retrieval_schema_that_excludes_its_markers() {
    use tokenfold_adapters::tools::retrieve_tool;

    let root = std::env::temp_dir().join(format!(
        "tokenfold-sdk-constrained-retrieve-tool-{}",
        std::process::id()
    ));
    let store = json!({"data_dir":root});
    for (protocol, fixture, schema) in [
        ("openai_chat", &FIXTURES[0], "/function/parameters"),
        ("anthropic_messages", &FIXTURES[1], "/input_schema"),
        ("openai_responses", &FIXTURES[2], "/parameters"),
    ] {
        let mut tool = retrieve_tool(fixture.format).unwrap();
        tool.pointer_mut(schema).unwrap()["properties"]["ref"]["enum"] =
            json!(["unrelated-reference"]);
        let body = catalog_prefix(
            &fixture.render(
                "queue-1",
                "queue-1",
                &fixture.wire(&reversible_rows().to_string()),
            ),
            &json!([tool]).to_string(),
        );
        let reply = native_wire(&reversible_wire(protocol, &body, &store));
        assert_eq!(reply["reason"], "no_retrieve_tool", "{protocol}");
        assert_eq!(reply["output"], body, "{protocol}");
        assert!(reply["receipt"]["retrieval"].is_null(), "{protocol}");
        assert!(!root.exists(), "{protocol}");
    }
}

#[test]
fn native_per_tool_caps_and_ratios_override_defaults_without_dropping_protected_rows() {
    let fixture = &FIXTURES[0];
    let mut rows = reversible_rows();
    rows["rows"][7]["status"] = json!("error");
    let body = fixture.render("queue-1", "queue-1", &fixture.wire(&rows.to_string()));
    let lossy = |policy| json!({"fidelity":"lossy","allow_unrecoverable":true,"policy":policy});
    let read_rows = |reply: &Value| {
        let wire: Value =
            serde_json::from_str(reply["output"].as_str().expect("provider result")).unwrap();
        let text = wire.pointer(fixture.unit_path).unwrap().as_str().unwrap();
        serde_json::from_str::<Value>(text).unwrap()
    };
    let baseline = native_request("openai_chat", &body, lossy(json!({"keep_ratio":1.0})));
    assert_eq!(read_rows(&baseline), rows);
    let capped = native_request(
        "openai_chat",
        &body,
        lossy(json!({"keep_ratio":1.0,"tools":{"queue":{"max_items":3}}})),
    );
    let selected = read_rows(&capped);
    let kept = selected["rows"].as_array().unwrap();
    assert_eq!(kept.len(), 3);
    assert!(kept.contains(&rows["rows"][7]));
    assert!(
        kept.iter()
            .all(|item| rows["rows"].as_array().unwrap().contains(item))
    );

    let globally_pruned = native_request("openai_chat", &body, lossy(json!({"keep_ratio":0.3})));
    assert_ne!(read_rows(&globally_pruned), rows);
    let overridden = native_request(
        "openai_chat",
        &body,
        lossy(json!({"keep_ratio":0.3,"tools":{"queue":{"keep_ratio":1.0}}})),
    );
    assert_eq!(read_rows(&overridden), rows);

    let unmatched = body.replacen(r#""name":"queue""#, r#""name":"other""#, 1);
    let ordinary = native_request(
        "openai_chat",
        &unmatched,
        lossy(json!({"keep_ratio":1.0,"tools":{"queue":{"max_items":3}}})),
    );
    assert_eq!(read_rows(&ordinary), rows);

    let lossless = native_request(
        "openai_chat",
        &body,
        json!({"policy":{"tools":{"queue":{"max_items":3}}}}),
    );
    assert_eq!(read_rows(&lossless), rows);
}

#[test]
fn native_per_tool_cap_is_shared_by_all_text_parts_of_each_result() {
    let mut rows = reversible_rows();
    rows["rows"][7]["status"] = json!("error");
    let multipart = json!([
        {"type":"text","text":reversible_rows().to_string()},
        {"type":"text","text":rows.to_string()}
    ]);
    let body = json!({
        "model":"fixture",
        "messages":[
            {"role":"assistant","tool_calls":[
                {"id":"a","type":"function","function":{"name":"queue","arguments":"{}"}},
                {"id":"b","type":"function","function":{"name":"queue","arguments":"{}"}}
            ]},
            {"role":"tool","tool_call_id":"a","content":multipart.clone()},
            {"role":"tool","tool_call_id":"b","content":multipart}
        ]
    });
    let reply = native_request(
        "openai_chat",
        &body.to_string(),
        json!({
            "fidelity":"lossy",
            "allow_unrecoverable":true,
            "policy":{"keep_ratio":1.0,"tools":{"queue":{"max_items":4}}}
        }),
    );
    assert_eq!(reply["changed"], true, "{reply}");
    let mut envelope: Value = serde_json::from_str(reply["output"].as_str().unwrap()).unwrap();
    for index in [1, 2] {
        let parts = envelope["messages"][index]["content"]
            .as_array_mut()
            .unwrap();
        assert_eq!(parts.len(), 2);
        let mut count = 0;
        for (part, item) in parts.iter_mut().enumerate() {
            let source = &body["messages"][index]["content"][part]["text"];
            let original: Value = serde_json::from_str(source.as_str().unwrap()).unwrap();
            let reduced: Value = serde_json::from_str(item["text"].as_str().unwrap()).unwrap();
            let kept = reduced["rows"].as_array().unwrap();
            assert!(
                kept.iter()
                    .all(|row| original["rows"].as_array().unwrap().contains(row))
            );
            if part == 1 {
                assert!(kept.contains(&rows["rows"][7]));
            }
            count += kept.len();
            item["text"] = source.clone();
        }
        assert_eq!(
            count, 4,
            "apply the cap to result {index}, not each part or tool name"
        );
    }
    assert_eq!(envelope, body);
}

#[test]
fn multipart_cap_accounts_for_json_below_the_unit_minimum() {
    let large = reversible_rows().to_string();
    let small = r#"{"rows":[1,2,3,4,5,6]}"#;
    let first = json!([{"type":"text","text":small},{"type":"text","text":large}]);
    let body = json!({
        "model":"fixture",
        "messages":[
            {"role":"assistant","tool_calls":[
                {"id":"a","type":"function","function":{"name":"queue","arguments":"{}"}},
                {"id":"b","type":"function","function":{"name":"queue","arguments":"{}"}}
            ]},
            {"role":"tool","tool_call_id":"a","content":first},
            {"role":"tool","tool_call_id":"b","content":large}
        ]
    });
    let reply = native_request(
        "openai_chat",
        &body.to_string(),
        json!({
            "fidelity":"lossy",
            "allow_unrecoverable":true,
            "policy":{"keep_ratio":1.0,"min_unit_tokens":100,"tools":{"queue":{"max_items":4}}}
        }),
    );
    let envelope: Value = serde_json::from_str(reply["output"].as_str().unwrap()).unwrap();
    assert_eq!(envelope["messages"][1], body["messages"][1]);
    let second = envelope["messages"][2]["content"].as_str().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(second).unwrap()["rows"]
            .as_array()
            .unwrap()
            .len(),
        4,
        "a fixed sibling in the first result must not veto the next same-name result"
    );
}

#[test]
fn reversible_multipart_caps_publish_only_emitted_rows_for_each_provider() {
    use tokenfold_core::retrieval_store::{RetrievalOutcome, RetrievalStore};

    let mut first = reversible_rows();
    for row in first["rows"].as_array_mut().unwrap() {
        row["source"] = json!("first");
    }
    let mut second = reversible_rows();
    second["rows"][7]["status"] = json!("error");
    let originals = [first.to_string(), second.to_string()];
    for (fixture, (protocol, path, kind)) in FIXTURES.iter().zip([
        ("openai_chat", "/messages/2/content", "text"),
        (
            "anthropic_messages",
            "/messages/2/content/0/content",
            "text",
        ),
        ("openai_responses", "/input/2/output", "input_text"),
    ]) {
        let single = fixture.render("a", "a", &fixture.wire(&originals[0]));
        let mut body: Value = serde_json::from_str(&single).unwrap();
        *body.pointer_mut(path).unwrap() = json!([
            {"type":kind,"text":originals[0]},
            {"type":kind,"text":originals[1]}
        ]);
        let body = catalog_prefix(&body.to_string(), &retrieve_catalog(protocol));
        let root = std::env::temp_dir().join(format!(
            "tokenfold-multipart-cap-{}-{protocol}",
            std::process::id()
        ));
        let store = json!({"namespace":"cap","data_dir":root});
        let mut wire = reversible_wire(protocol, &body, &store);
        wire["options"]["policy"] = json!({"keep_ratio":1.0,"tools":{"queue":{"max_items":4}}});
        let reply = native_wire(&wire);
        assert_eq!(
            reply["receipt"]["retrieval"]["marker_count"], 36,
            "{protocol}"
        );
        let envelope: Value = serde_json::from_str(reply["output"].as_str().unwrap()).unwrap();
        let reader = RetrievalStore::filesystem(root.join("retrieve"));
        let parts = envelope.pointer(path).unwrap().as_array().unwrap();
        assert_eq!(parts.len(), 2, "{protocol}");
        let mut inline = 0;
        for (index, part) in parts.iter().enumerate() {
            let text = part["text"].as_str().unwrap();
            let visible: Value = serde_json::from_str(text).unwrap();
            for row in visible["rows"].as_array().unwrap() {
                if row.get("$tf_ref").is_none() {
                    inline += 1;
                    let hash = hex_sha256(&serde_json::to_vec(row).unwrap());
                    assert!(
                        matches!(reader.retrieve(&hash, "cap"), RetrievalOutcome::Missing),
                        "{protocol}: an inline row was published from a discarded proposal"
                    );
                }
            }
            if index == 1 {
                assert!(
                    visible["rows"]
                        .as_array()
                        .unwrap()
                        .contains(&second["rows"][7])
                );
            }
            let restored =
                tokenfold_core::sdk::restore_json(&json!({"text":text,"store":store}).to_string())
                    .unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&restored).unwrap()["output"],
                originals[index],
                "{protocol}",
            );
        }
        assert_eq!(inline, 4, "{protocol}");
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn multipart_cap_excludes_only_pure_in_scope_replay_markers() {
    let protocol = "openai_chat";
    let fixture = &FIXTURES[0];
    let root = std::env::temp_dir().join(format!("tokenfold-replay-cap-{}", std::process::id()));
    let store = json!({"namespace":"cap","data_dir":root});
    let catalog = retrieve_catalog(protocol);
    let prepare = |part: &str, max_items: usize| {
        let body = catalog_prefix(&fixture.render("a", "a", part), &catalog);
        let mut wire = reversible_wire(protocol, &body, &store);
        wire["options"]["policy"] =
            json!({"keep_ratio":1.0,"tools":{"queue":{"max_items":max_items}}});
        let reply = native_wire(&wire);
        serde_json::from_str::<Value>(reply["output"].as_str().unwrap()).unwrap()
    };
    let count_inline = |text: &str| {
        let rows: Value = serde_json::from_str(text).unwrap();
        rows["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row.get("$tf_ref").is_none())
            .count()
    };
    let restore = |text: &str| {
        serde_json::from_str::<Value>(
            &tokenfold_core::sdk::restore_json(&json!({"text":text,"store":store}).to_string())
                .unwrap(),
        )
        .unwrap()
    };
    let original = reversible_rows();
    let original_text = original.to_string();
    let seed_part = fixture.wire(&original_text);
    let seed = prepare(&seed_part, 2);
    let marked = seed["messages"][2]["content"].as_str().unwrap();
    assert_eq!(count_inline(marked), 2);
    assert_eq!(restore(marked)["output"], original_text);

    let replay: Value = serde_json::from_str(marked).unwrap();
    let rows = replay["rows"].as_array().unwrap();
    let marker = rows
        .iter()
        .find(|row| row.get("$tf_ref").is_some())
        .unwrap();
    let mut business_row = marker.clone();
    business_row["status"] = json!("row data, not a marker");
    let mut malformed = marker.clone();
    malformed["$tf_ref"]["hash"] = json!("not-a-hash");
    let mut foreign = marker.clone();
    foreign["$tf_ref"]["namespace"] = json!("other");
    let lookalike = |value| json!({"rows":[original["rows"][0], original["rows"][1], value]});
    for (label, first, expected) in [
        ("pure replay", marked.to_owned(), 2),
        (
            "ordinary row with marker field",
            lookalike(business_row).to_string(),
            1,
        ),
        ("malformed pure marker", lookalike(malformed).to_string(), 1),
        ("foreign namespace", lookalike(foreign).to_string(), 1),
    ] {
        let mut new = reversible_rows();
        for row in new["rows"].as_array_mut().unwrap() {
            row["source"] = json!(label);
        }
        let second = new.to_string();
        let parts = json!([{"type":"text","text":first},{"type":"text","text":second}]);
        let parts_text = parts.to_string();
        let envelope = prepare(&parts_text, 4);
        let parts = envelope["messages"][2]["content"].as_array().unwrap();
        assert_eq!(parts[0]["text"], first, "{label}");
        let projected = parts[1]["text"].as_str().unwrap();
        assert_eq!(count_inline(projected), expected, "{label}");
        assert_eq!(restore(projected)["output"], second, "{label}");
        if label == "foreign namespace" {
            assert_eq!(restore(&first)["error"]["code"], "namespace_denied");
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn trusted_tool_limits_apply_and_reversible_caps_restore_exact_rows() {
    use tokenfold_adapters::sdk::{SdkClient, client_prepare_request_json};

    let fixture = &FIXTURES[0];
    let protocol = "openai_chat";
    let original = reversible_rows().to_string();
    let body = fixture.render("queue-1", "queue-1", &fixture.wire(&original));
    let text = |reply: &Value| {
        let envelope: Value =
            serde_json::from_str(reply["output"].as_str().expect("provider result")).unwrap();
        envelope
            .pointer(fixture.unit_path)
            .unwrap()
            .as_str()
            .unwrap()
            .to_owned()
    };

    let root = std::env::temp_dir().join(format!(
        "tokenfold-provider-tool-cap-{}",
        std::process::id()
    ));
    std::fs::create_dir(&root).unwrap();
    let config = root.join("policy.toml");
    std::fs::write(&config, "[policy.tools.queue]\nmax_items = 3\n").unwrap();
    let client = SdkClient::open(&json!({"config_path":config}).to_string()).unwrap();
    let wire = json!({
        "protocol":protocol, "request":body,
        "options":{"fidelity":"lossy","allow_unrecoverable":true,
                  "policy":{"tools":{"queue":{"max_items":18}}}}
    });
    let result: Value =
        serde_json::from_str(&client_prepare_request_json(&client, &wire.to_string()).unwrap())
            .unwrap();
    let selected: Value = serde_json::from_str(&text(&result)).unwrap();
    assert_eq!(selected["rows"].as_array().unwrap().len(), 3);

    let store = json!({"namespace":"cap","data_dir":root});
    let with_retrieve = catalog_prefix(&body, &retrieve_catalog(protocol));
    let mut wire = reversible_wire(protocol, &with_retrieve, &store);
    wire["options"]["policy"] = json!({"tools":{"queue":{"max_items":3}}});
    let reversible = native_wire(&wire);
    let marked = text(&reversible);
    let marked_rows: Value = serde_json::from_str(&marked).unwrap();
    let marked_rows = marked_rows["rows"].as_array().unwrap();
    assert_eq!(marked_rows.len(), 20);
    assert_eq!(
        marked_rows
            .iter()
            .filter(|row| row.get("$tf_ref").is_none())
            .count(),
        3
    );
    let restored =
        tokenfold_core::sdk::restore_json(&json!({"text":marked,"store":store}).to_string())
            .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&restored).unwrap()["output"],
        original
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn read_lifecycle_replaces_only_superseded_whole_reads_and_restores_exact_text() {
    let root =
        std::env::temp_dir().join(format!("tokenfold-read-lifecycle-{}", std::process::id()));
    let store = json!({"namespace":"reads","data_dir":root});
    let protocol = "openai_chat";
    let whole = json!({"file_path":"/tmp/rows.json"});
    let previous = reversible_rows().to_string();
    let latest = previous.replace("original tool record", "updated tool record");
    let call = |id: &str, args: &Value| {
        json!({"role":"assistant","tool_calls":[{"id":id,"type":"function",
            "function":{"name":"read_file","arguments":args.to_string()}}]})
    };
    let request = |args: &Value, first: &str| {
        let body = json!({"model":"fixture","messages":[
            {"role":"user","content":"Check the queue."},
            call("first", &whole),
            {"role":"tool","tool_call_id":"first","content":first},
            call("second", args),
            {"role":"tool","tool_call_id":"second","content":latest}
        ]});
        catalog_prefix(&body.to_string(), &retrieve_catalog(protocol))
    };
    let prepare = |body: &str, policy: Value| {
        let mut wire = reversible_wire(protocol, body, &store);
        wire["options"]["policy"] = policy;
        native_wire(&wire)
    };
    let enabled = json!({"read_lifecycle":true});
    for (args, policy) in [
        (whole.clone(), json!({})),
        (
            whole.clone(),
            json!({"read_lifecycle":true,"frozen_prefix_messages":3}),
        ),
        (
            json!({"file_path":"/tmp/rows.json","offset":3}),
            enabled.clone(),
        ),
        (json!({"file_path":"/tmp/other.json"}), enabled.clone()),
    ] {
        let body = request(&args, &previous);
        let reply = prepare(&body, policy);
        assert!(reply["output"].as_str() == Some(body.as_str()));
        assert!(reply["receipt"]["retrieval"].is_null());
        assert!(!root.exists());
    }

    let body = request(&whole, &previous);
    for guarded in [
        body.replace("read_file", "Read"),
        body.replace(
            &serde_json::to_string(&latest).unwrap(),
            &serde_json::to_string(r#"{"error":true}"#).unwrap(),
        ),
    ] {
        let reply = prepare(&guarded, enabled.clone());
        assert!(reply["receipt"]["retrieval"].is_null());
        assert!(!root.exists());
    }
    let reply = prepare(&body, enabled);
    assert_eq!(reply["fidelity"], "reversible");
    assert_eq!(reply["receipt"]["retrieval"]["marker_count"], 1);
    let output = reply["output"].as_str().unwrap();
    let envelope: Value = serde_json::from_str(output).unwrap();
    let marker = envelope["messages"][2]["content"].as_str().unwrap();
    assert!(marker.len() < previous.len());
    assert!(output == request(&whole, marker));
    let restored =
        tokenfold_core::sdk::restore_json(&json!({"text":marker,"store":store}).to_string())
            .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&restored).unwrap()["output"],
        previous
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn native_read_protection_requires_a_confident_single_data_path() {
    let lossy = json!({"fidelity":"lossy","allow_unrecoverable":true,"policy":{"keep_ratio":0.4}});
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        let content = fixture.wire(&reversible_rows().to_string());
        let request = fixture
            .render("read-1", "read-1", &content)
            .replacen(
                r#""name":"queue""#,
                r#""name":"mcp__filesystem__read_file""#,
                1,
            )
            .replace(r#"\"z\": 1e+02"#, r#"\"file_path\": \"src/main.rs\""#)
            .replace(r#""z": 1e+02"#, r#""file_path": "src/main.rs""#);
        for path in [
            "src/main.rs",
            "Makefile",
            "../export.json",
            "main.rs:part.json",
        ] {
            let code = request.replace("src/main.rs", path);
            let kept = native_request(protocol, &code, lossy.clone());
            assert!(
                kept["output"].as_str() == Some(code.as_str()),
                "{protocol} must protect read of {path}"
            );
        }
        let data = request.replace("src/main.rs", "exports/queue.json");
        let shrunk = native_request(protocol, &data, lossy.clone());
        assert!(
            shrunk["output"]
                .as_str()
                .is_some_and(|wire| wire.len() < data.len()),
            "{protocol} should still prune a matched data read"
        );
        let mut disabled = lossy.clone();
        disabled["policy"]["protect_reads"] = json!(false);
        let shrunk = native_request(protocol, &request, disabled);
        assert!(
            shrunk["output"]
                .as_str()
                .is_some_and(|wire| wire.len() < request.len()),
            "{protocol} should honor the explicit alias opt-out"
        );
    }
}

#[test]
fn protection_pack_is_pinned_at_sdk_open_and_cannot_be_weakened_by_requests() {
    use tokenfold_adapters::sdk::{SdkClient, client_prepare_request_json};
    use tokenfold_core::retrieval_store::hex_sha256;
    let root = std::env::temp_dir().join(format!("tokenfold-sdk-pack-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let pack = root.join("protect.toml");
    let config = root.join("policy.toml");
    let rules = "version=1\n[[protect]]\nkind='json_text'\ntool='queue'\n";
    std::fs::write(&pack, rules).unwrap();
    std::fs::write(
        &config,
        format!(
            "[policy.protection_pack]\npath={}\nsha256='{}'\n",
            json!(pack),
            hex_sha256(rules.as_bytes())
        ),
    )
    .unwrap();
    let settings = json!({"config_path":config}).to_string();
    let client = SdkClient::open(&settings).unwrap();
    std::fs::write(&pack, rules.replace("queue", "other")).unwrap();
    assert!(SdkClient::open(&settings).is_err());
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        let body = fixture.render(
            "queue-1",
            "queue-1",
            &fixture.wire(&reversible_rows().to_string()),
        );
        let options = json!({"fidelity":"lossy","allow_unrecoverable":true,"policy":{"keep_ratio":0.4,"exclude_tools":[]}});
        let baseline = native_request(protocol, &body, options.clone());
        assert_ne!(baseline["output"], body);
        let wire = json!({"protocol":protocol,"request":body,"options":options});
        let result: Value =
            serde_json::from_str(&client_prepare_request_json(&client, &wire.to_string()).unwrap())
                .unwrap();
        assert_eq!(result["output"], body, "{protocol}");
        assert_ne!(
            baseline["receipt"]["feature_digest"],
            result["receipt"]["feature_digest"]
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn responses_continuation_cannot_clear_exclusions_with_an_output_name() {
    let output = serde_json::to_string_pretty(&reversible_rows()).unwrap();
    let wire = json!({"model":"fixture","previous_response_id":"resp_fixture","input":[
        {"type":"function_call_output","call_id":"a","name":"public","output":output}
    ]})
    .to_string();
    let prepare = |options| native_request("openai_responses", &wire, options)["output"].clone();
    assert_ne!(prepare(json!({})), wire);
    assert_eq!(prepare(json!({"policy":{"exclude_tools":["queue"]}})), wire);
}

#[test]
fn native_tool_exclusions_keep_lossy_outputs_exact_and_change_the_policy_digest() {
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        let rows = reversible_rows().to_string();
        let body = fixture.render("queue-1", "queue-1", &fixture.wire(&rows));
        let mut options =
            json!({"fidelity":"lossy","allow_unrecoverable":true,"policy":{"keep_ratio":0.4}});
        let allowed = native_request(protocol, &body, options.clone());
        assert_ne!(
            allowed["output"].as_str(),
            Some(body.as_str()),
            "{protocol}"
        );
        options["policy"]["exclude_tools"] = json!(["queue", "queue"]);
        for name in [json!(null), json!(""), json!(" ")] {
            let unknown = body.replacen(r#""name":"queue""#, &format!(r#""name":{name}"#), 1);
            assert_ne!(unknown, body);
            assert_eq!(
                native_request(protocol, &unknown, options.clone())["output"],
                unknown,
                "{protocol}"
            );
        }
        let excluded = native_request(protocol, &body, options);
        assert_eq!(
            excluded["output"].as_str(),
            Some(body.as_str()),
            "{protocol}"
        );
        assert_ne!(
            allowed["receipt"]["feature_digest"], excluded["receipt"]["feature_digest"],
            "{protocol}"
        );
    }
}

#[test]
fn irreversible_request_prunes_only_the_proven_tool_span_without_retrieval() {
    let rows = reversible_rows();
    let options =
        json!({"fidelity":"lossy","allow_unrecoverable":true,"policy":{"keep_ratio":0.4}});
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        let body = fixture.render("queue-1", "queue-1", &fixture.wire(&rows.to_string()));
        let reply = native_request(protocol, &body, options.clone());
        let output = reply["output"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(output).unwrap();
        let text = parsed.pointer(fixture.unit_path).unwrap().as_str().unwrap();
        let reduced: Value = serde_json::from_str(text).unwrap();
        let source_rows = rows["rows"].as_array().unwrap();
        let kept = reduced["rows"].as_array().unwrap();
        assert!(
            kept.len() < source_rows.len() && !kept.is_empty(),
            "{protocol}"
        );
        assert!(kept.iter().all(|row| source_rows.contains(row)));
        assert_eq!(
            output,
            fixture.render("queue-1", "queue-1", &fixture.wire(text))
        );
        assert!(reply["receipt"]["retrieval"].is_null());
        assert_eq!(reply["receipt"]["units"][0]["fidelity"], "lossy");
        assert_eq!(reply["receipt"]["quality"]["gate_passed"], false);

        let read = body
            .replacen(r#""name":"queue""#, r#""name":"Read""#, 1)
            .replace(r#"\"z\": 1e+02"#, r#"\"file_path\": \"src/main.rs\""#)
            .replace(r#""z": 1e+02"#, r#""file_path": "src/main.rs""#);
        let protected = native_request(protocol, &read, options.clone());
        assert_eq!(
            protected["output"].as_str(),
            Some(read.as_str()),
            "{protocol}"
        );
        assert!(protected["receipt"]["retrieval"].is_null(), "{protocol}");
    }
}

#[test]
fn audio_passthrough_is_reported_without_claiming_exact_provider_tokens() {
    let fixture = &FIXTURES[0];
    let original = r#"{ "items" : [ 1, 2, 3, 4, 5 ] }"#;
    let body = |text: &str| {
        fixture.render("queue-1", "queue-1", &fixture.wire(text))
            .replace(r#""content":"Keep  this""#, r#""content":[{"type":"text","text":"Run the queue check"},{ "type":"input_audio", "input_audio":{"data":"QQ\u003d\u003d","format":"wav"}}]"#)
            .replace(r#""role":"assistant","content":null"#, r#""role":"assistant","content":null,"audio":{ "id":"audio\/untouched" }"#)
            .replace(r#""model":"fixture""#, r#""model":"gpt-4o""#)
    };
    let wire = body(original);
    let reply = native_request("openai_chat", &wire, json!({"fidelity":"lossless"}));
    assert_eq!(reply["output"], body(r#"{"items":[1,2,3,4,5]}"#));
    assert_eq!(reply["exact"], false);
    let parts = &reply["receipt"]["passthrough"];
    assert_eq!(parts.as_array().unwrap().len(), 2);
    assert_eq!(
        parts[0],
        json!({"kind":"audio","path":"/messages/0/content/1","token_count":{"basis":"unavailable","tokens":null}})
    );
    assert_eq!(parts[1]["path"], "/messages/1/audio");
    let observed = native_request("openai_chat", &wire, json!({"mode":"observe"}));
    assert_eq!(observed["output"], wire);
    assert_eq!(observed["receipt"]["passthrough"], *parts);
    let hard = native_request(
        "openai_chat",
        &wire,
        json!({"target_tokens":4000,"require_target":true}),
    );
    assert_eq!(hard["error"]["code"], "unknown");
    assert_eq!(hard["error"]["receipt"]["passthrough"], *parts);
}

#[test]
fn responses_audio_uses_the_selected_route_instead_of_an_unrelated_messages_array() {
    let wire = r#"{"model":"gpt-4o","messages":[],"input":[
        {"type":"message","role":"user","content":[
            { "type":"input_audio", "input_audio":{"data":"QQ\u003d\u003d","format":"wav"} }
        ]}
    ]}"#;
    let passthrough = json!([{
        "kind":"audio",
        "path":"/input/0/content/0",
        "token_count":{"basis":"unavailable","tokens":null}
    }]);
    let reply = native_request("openai_responses", wire, json!({}));
    assert_eq!(reply["output"], wire);
    assert_eq!(reply["receipt"]["passthrough"], passthrough);
    assert_eq!(reply["exact"], false);

    let hard = native_request(
        "openai_responses",
        wire,
        json!({"target_tokens":4000,"require_target":true}),
    );
    assert_eq!(hard["error"]["code"], "unknown");
    assert_eq!(hard["error"]["receipt"]["passthrough"], passthrough);
    assert!(hard.get("output").is_none());

    let forwarded = compress_observations_with_receipts(
        AdapterFormat::OpenAiResponses,
        wire.as_bytes(),
        &enabled(),
        &lossless(),
        None,
    )
    .unwrap();
    assert_eq!(forwarded.outcome.bytes, wire.as_bytes());
    assert_eq!(
        serde_json::to_value(forwarded.passthrough).unwrap(),
        passthrough
    );

    let chat = native_request("openai_chat", wire, json!({}));
    assert_eq!(chat["output"], wire);
    assert!(chat["receipt"].get("passthrough").is_none());
}

#[test]
fn opaque_media_keep_wire_bytes_and_prevent_false_budget_guarantees() {
    for (protocol, wire, path, kind) in [
        (
            "openai_chat",
            r#"{"model":"gpt-4o","messages":[{"role":"user","content":[{"type":"file","file":{"file_data":"data:application/pdf;base64,private"}}]}]}"#,
            "/messages/0/content/0",
            "document",
        ),
        (
            "openai_responses",
            r#"{"model":"gpt-4o","input":[{"type":"message","role":"user","content":[{"type":"input_file","file_url":"https:\/\/example.invalid/private"}]}]}"#,
            "/input/0/content/0",
            "document",
        ),
        (
            "openai_responses",
            r#"{"model":"gpt-4o","input":[{"type":"custom_tool_call_output","call_id":"a","output":[{"type":"input_file","file_id":"private"}]}]}"#,
            "/input/0/output/0",
            "document",
        ),
        (
            "anthropic_messages",
            r#"{"model":"claude-sonnet-4-6","messages":[{"role":"user","content":[{"type":"tool_result","tool_use_id":"a","content":[{"type":"document","source":{"type":"file","file_id":"private"}}]}]}]}"#,
            "/messages/0/content/0/content/0",
            "document",
        ),
        (
            "gemini_generate",
            r#"{"contents":[{"role":"user","parts":[{"inlineData":{"mimeType":"application/pdf","data":"private"}},{"functionResponse":{"name":"x","response":{"type":"document"}}}]}]}"#,
            "/contents/0/parts/0",
            "document",
        ),
        (
            "gemini_generate",
            r#"{"contents":[{"role":"user","parts":[{"file_data":{"mime_type":"TEXT/plain","file_uri":"gs://private"}}]}]}"#,
            "/contents/0/parts/0",
            "document",
        ),
        (
            "openai_chat",
            r#"{"model":"gpt-4o","messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://example.invalid/private"}}]}]}"#,
            "/messages/0/content/0",
            "image",
        ),
        (
            "openai_responses",
            r#"{"model":"gpt-4o","input":[{"role":"user","content":[{"type":"input_image","file_id":"private"}]}]}"#,
            "/input/0/content/0",
            "image",
        ),
        (
            "openai_responses",
            r#"{"model":"gpt-4o","input":[{"type":"computer_call_output","call_id":"screen","output":{"type":"computer_screenshot","file_id":"private"}}]}"#,
            "/input/0/output",
            "image",
        ),
        (
            "anthropic_messages",
            r#"{"messages":[{"role":"user","content":[{"type":"tool_result","tool_use_id":"x","content":[{"type":"image","source":{"type":"base64","data":"private"}}]}]}]}"#,
            "/messages/0/content/0/content/0",
            "image",
        ),
        (
            "gemini_generate",
            r#"{"contents":[{"parts":[{"fileData":{"mimeType":"VIDEO/mp4","fileUri":"gs://private"}}]}]}"#,
            "/contents/0/parts/0",
            "video",
        ),
        (
            "gemini_generate",
            r#"{"contents":[{"parts":[{"fileData":{"fileUri":"gs://private"}}]}]}"#,
            "/contents/0/parts/0",
            "file",
        ),
        (
            "gemini_generate",
            r#"{"contents":[{"parts":[{"function_response":{"name":"x","response":{"parts":[{"inlineData":{"mimeType":"video/mp4"}}]},"parts":[{"inline_data":{"mime_type":"image/png","data":"private"}}]}}]}]}"#,
            "/contents/0/parts/0/function_response/parts/0",
            "image",
        ),
    ] {
        let expected =
            json!([{"kind":kind,"path":path,"token_count":{"basis":"unavailable","tokens":null}}]);
        let reply = native_request(protocol, wire, json!({}));
        assert_eq!(reply["output"], wire, "{protocol}: {reply}");
        assert_eq!(reply["receipt"]["passthrough"], expected);
        assert_eq!(reply["exact"], false);
        let hard = native_request(
            protocol,
            wire,
            json!({"target_tokens":4000,"require_target":true}),
        );
        assert_eq!(hard["error"]["code"], "unknown", "{protocol}: {hard}");
        assert_eq!(hard["error"]["receipt"]["passthrough"], expected);
        assert!(hard.get("output").is_none());
        assert!(!hard.to_string().contains("private"));
    }
}

#[test]
fn gemini_receipt_lists_media_parts_but_not_arbitrary_tool_payloads() {
    let wire = r#"{"contents":[{"role":"user","parts":[{"inlineData":{"mimeType":"audio/wav","data":"AQID"}},{"fileData":{"mimeType":"audio/mpeg","fileUri":"gs://fixture/opaque"}},{"inlineData":{"mimeType":"image/png","data":"ignored"}},{"functionResponse":{"name":"fake","response":{"type":"audio"}}}]}]}"#;
    let reply = native_request("gemini_generate", wire, json!({}));
    assert_eq!(reply["output"], wire);
    assert_eq!(reply["exact"], false);
    let passthrough = reply["receipt"]["passthrough"].as_array().unwrap();
    assert_eq!(passthrough.len(), 3);
    assert_eq!(passthrough[2]["kind"], "image");
    assert_eq!(passthrough[2]["path"], "/contents/0/parts/2");
    assert_eq!(passthrough[0]["path"], "/contents/0/parts/0");
    assert_eq!(passthrough[1]["path"], "/contents/0/parts/1");
    assert!(
        passthrough
            .iter()
            .all(|part| part["token_count"]["tokens"].is_null())
    );
}

#[test]
fn recent_user_turns_allow_lossless_edits_but_never_omit_tool_rows() {
    let rows = reversible_rows();
    let pretty = serde_json::to_string_pretty(&rows).unwrap();
    let lossy = json!({"fidelity":"lossy","allow_unrecoverable":true,
        "policy":{"keep_ratio":0.4,"protect_recent_turns":1}});
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        let responses = protocol == "openai_responses";
        let field = if responses { "input" } else { "messages" };
        let turn = |id: &str, prompt: &str| {
            let mut body: Value =
                serde_json::from_str(&fixture.render(id, id, &fixture.wire(&pretty))).unwrap();
            let mut items = body[field].as_array_mut().unwrap().split_off(0);
            if responses {
                items.rotate_right(1);
            } else if protocol == "anthropic_messages" {
                items[2]["content"].as_array_mut().unwrap().truncate(1);
            }
            items[0]["content"] = json!(prompt);
            items
        };
        let mut items = turn("older", "Analyze the older queue in detail.");
        items.extend(turn("recent", "Run the regular queue check."));
        let mut body = json!({"model":"fixture"});
        body[field] = json!(items);
        let body = body.to_string();
        let reply = native_request(protocol, &body, lossy.clone());
        assert_eq!(reply["changed"], true, "{protocol}: {reply}");
        let output: Value = serde_json::from_str(reply["output"].as_str().unwrap()).unwrap();
        let tail = fixture.unit_path.splitn(4, '/').nth(3).unwrap();
        let first = if responses { 3 } else { 2 };
        let second = if responses { 7 } else { 5 };
        let old = output
            .pointer(&format!("/{field}/{first}/{tail}"))
            .unwrap()
            .as_str()
            .unwrap();
        let new = output
            .pointer(&format!("/{field}/{second}/{tail}"))
            .unwrap()
            .as_str()
            .unwrap();
        let old: Value = serde_json::from_str(old).unwrap();
        assert!(
            old["rows"].as_array().unwrap().len() < rows["rows"].as_array().unwrap().len(),
            "{protocol}"
        );
        assert_eq!(
            serde_json::from_str::<Value>(new).unwrap(),
            rows,
            "{protocol}"
        );
        assert!(
            new.len() < pretty.len(),
            "{protocol}: lossless fallback must still run"
        );
    }
}

#[test]
fn latest_user_analysis_intent_blocks_omission_not_lossless_compression() {
    let rows = reversible_rows();
    let pretty = serde_json::to_string_pretty(&rows).unwrap();
    let mut options =
        json!({"fidelity":"lossy","allow_unrecoverable":true,"policy":{"keep_ratio":0.4}});
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        for (prompt, protected) in [
            ("Please analyze the original queue results in detail.", true),
            ("Please, could you audit the original queue results?", true),
            ("Please, could the operator audit the queue results?", false),
        ] {
            let body = fixture
                .render("first", "first", &fixture.wire(&pretty))
                .replace("Keep  this", prompt);
            let reply = native_request(protocol, &body, options.clone());
            assert_eq!(reply["changed"], true, "{protocol}: {prompt}");
            let output: Value = serde_json::from_str(reply["output"].as_str().unwrap()).unwrap();
            let text = output.pointer(fixture.unit_path).unwrap().as_str().unwrap();
            let actual: Value = serde_json::from_str(text).unwrap();
            if protected {
                assert_eq!(actual, rows, "{protocol}: {prompt}");
                assert_eq!(
                    reply["receipt"]["units"][0]["lossless_proof"], "json_whitespace_only",
                    "{protocol}: {prompt}"
                );
            } else {
                assert!(
                    actual["rows"].as_array().unwrap().len()
                        < rows["rows"].as_array().unwrap().len(),
                    "{protocol}: {prompt}"
                );
            }
        }
    }
    options["policy"]["protect_recent_turns"] = json!(null);
    let body = FIXTURES[0].render("first", "first", &FIXTURES[0].wire(&pretty));
    assert_eq!(
        native_request("openai_chat", &body, options)["error"]["code"],
        "bad_option"
    );
}

#[test]
fn analysis_and_recent_turn_protection_do_not_publish_reversible_evidence() {
    let root = std::env::temp_dir().join(format!("tokenfold-turn-guard-{}", std::process::id()));
    let store = json!({"namespace":"sdk","data_dir":root});
    let fixture = &FIXTURES[0];
    let rows = reversible_rows();
    let pretty = serde_json::to_string_pretty(&rows).unwrap();
    let template = catalog_prefix(
        &fixture.render("first", "first", &fixture.wire(&pretty)),
        &retrieve_catalog("openai_chat"),
    );
    for (prompt, recent) in [
        ("Please audit the original data.", 0),
        ("Please, could you audit the original data?", 0),
        ("Run the regular queue check.", 1),
    ] {
        let body = template.replace("Keep  this", prompt);
        let mut call = reversible_wire("openai_chat", &body, &store);
        call["options"]["policy"]["protect_recent_turns"] = json!(recent);
        let reply = native_wire(&call);
        let output: Value = serde_json::from_str(reply["output"].as_str().unwrap()).unwrap();
        let held = output.pointer(fixture.unit_path).unwrap().as_str().unwrap();
        assert_eq!(serde_json::from_str::<Value>(held).unwrap(), rows);
        assert!(held.len() < pretty.len());
        assert!(reply["receipt"]["retrieval"].is_null());
        assert!(!root.exists());
    }
}

#[test]
fn reversible_request_restores_tool_results_without_rewriting_the_envelope() {
    let root = std::env::temp_dir().join(format!(
        "tokenfold-sdk-provider-reversible-{}",
        std::process::id()
    ));
    let store = json!({"namespace":"sdk","data_dir":root});
    let original = reversible_rows().to_string();
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        let catalog = retrieve_catalog(protocol);
        let body = catalog_prefix(
            &fixture.render("queue-1", "queue-1", &fixture.wire(&original)),
            &catalog,
        );
        let reply = native_wire(&reversible_wire(protocol, &body, &store));
        assert_eq!(reply["fidelity"], "reversible", "{protocol}");
        assert!(
            reply["receipt"]["retrieval"]["marker_count"]
                .as_u64()
                .unwrap()
                > 1,
            "{protocol}"
        );
        let output = reply["output"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(output).unwrap();
        let marked = parsed.pointer(fixture.unit_path).unwrap().as_str().unwrap();
        assert!(marked.contains("$tf_ref"));
        let expected = catalog_prefix(
            &fixture.render("queue-1", "queue-1", &fixture.wire(marked)),
            &catalog,
        );
        assert_eq!(output, expected, "{protocol}");
        assert!(reply["receipt"]["units"][0].get("lossless_proof").is_none());
        let restored =
            tokenfold_core::sdk::restore_json(&json!({"text":marked,"store":store}).to_string())
                .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&restored).unwrap()["output"],
            original
        );
        let marked_rows: Value = serde_json::from_str(marked).unwrap();
        let (index, row) = marked_rows["rows"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .find(|(_, row)| row.get("$tf_ref").is_some())
            .unwrap();
        let argument = json!({"ref":row["$tf_ref"].to_string()});
        let restored_row = tokenfold_core::sdk::restore_json(
            &json!({"text":argument["ref"],"store":store}).to_string(),
        )
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&restored_row).unwrap()["output"],
            reversible_rows()["rows"][index].to_string()
        );

        let replay = native_wire(&reversible_wire(protocol, output, &store));
        assert_eq!(replay["output"], output);
        assert!(replay["receipt"]["retrieval"].is_null());
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reversible_provider_prose_uses_latest_user_text_and_preserves_the_wire() {
    let root =
        std::env::temp_dir().join(format!("tokenfold-provider-prose-{}", std::process::id()));
    let store = json!({"namespace":"sdk","data_dir":root});
    let filler = "The port staff checks inventory before dispatch. ".repeat(55);
    let answer = "線路的重試延遲是七秒。";
    let prose = format!("# Dispatch\r\nIntro.\r\n{filler}{answer}{filler}\r\nEnd.\r\n");
    let nested = json!({"tool_data":{"memo":prose,"id":u64::MAX},"tag":"untouched"}).to_string();
    let query = "線路重試延遲是多少？";
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        let catalog = retrieve_catalog(protocol);
        let body = |text: &str, topic: &str| {
            catalog_prefix(
                &fixture.render("queue-1", "queue-1", &fixture.wire(text)),
                &catalog,
            )
            .replace(
                r#""content":"Keep  this""#,
                &format!(r#""content":"{topic}""#),
            )
            .replace(
                r#""text":"Keep  this"}]}"#,
                &format!(r#""text":"{topic}"}}]}}"#),
            )
        };
        for (original, kind) in [(&prose, "prose"), (&nested, "json_text")] {
            let unrelated = body(original, "Unrelated question");
            let unchanged = native_wire(&reversible_wire(protocol, &unrelated, &store));
            assert_eq!(unchanged["output"], unrelated, "{protocol}: {kind}");

            let request = body(original, query);
            let reply = native_wire(&reversible_wire(protocol, &request, &store));
            assert_eq!(
                reply["changed"], true,
                "{protocol}: {kind}: {}",
                reply["reason"]
            );
            let output = reply["output"].as_str().unwrap();
            let parsed: Value = serde_json::from_str(output).unwrap();
            let marked = parsed.pointer(fixture.unit_path).unwrap().as_str().unwrap();
            assert!(
                marked.contains("$tf_text_v1") && marked.contains(answer),
                "{protocol}"
            );
            assert_eq!(output, body(marked, query), "{protocol}");
            let restored = tokenfold_core::sdk::restore_json(
                &json!({"text":marked,"store":store}).to_string(),
            )
            .unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&restored).unwrap()["output"],
                original.as_str()
            );
            assert_eq!(reply["receipt"]["units"][0]["fidelity"], "reversible");
            assert_eq!(reply["receipt"]["units"][0]["kind"], kind);
            assert_eq!(reply["receipt"]["quality"]["gate_passed"], false);
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reversible_provider_can_select_generic_line_records() {
    let root =
        std::env::temp_dir().join(format!("tokenfold-provider-records-{}", std::process::id()));
    let store = json!({"namespace":"sdk","data_dir":root});
    let fixture = &FIXTURES[0];
    let catalog = retrieve_catalog("openai_chat");
    let filler = "Dispatch staff counted reserve stock. Storage remained unchanged.\r\n".repeat(22);
    let record = "Station nine retry delay is seven seconds. Its fallback remains enabled.\r\n";
    let original = format!("Dispatch register.\r\n{filler}{record}{filler}End of register.\r\n");
    let body = |text: &str| {
        catalog_prefix(
            &fixture.render("queue-1", "queue-1", &fixture.wire(text)),
            &catalog,
        )
        .replace("Keep  this", "station nine retry delay")
    };
    let mut call = reversible_wire("openai_chat", &body(&original), &store);
    call["options"]["compressors"] = json!(["record_select"]);
    let reply = native_wire(&call);
    let response = reply["output"].as_str().unwrap();
    let parsed: Value = serde_json::from_str(response).unwrap();
    let marked = parsed.pointer(fixture.unit_path).unwrap().as_str().unwrap();
    let frame: Value = serde_json::from_str(marked).unwrap();
    assert!(
        frame["$tf_text_v1"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .any(|part| part.contains(record))
    );
    assert_eq!(response, body(marked));
    assert_eq!(reply["receipt"]["retrieval"]["marker_count"], 2);
    let restored =
        tokenfold_core::sdk::restore_json(&json!({"text":marked,"store":store}).to_string())
            .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&restored).unwrap()["output"],
        original
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reversible_provider_search_keeps_exact_hits_and_preserves_the_envelope() {
    let root =
        std::env::temp_dir().join(format!("tokenfold-provider-search-{}", std::process::id()));
    let store = json!({"namespace":"sdk","data_dir":root});
    let path = "operations/service-readiness/dispatch-guide.md";
    let hit = format!("{path}:27:incident needle is here\r\n");
    let original = format!(
        "{}{hit}{}",
        format!("{path}:2:generic spare inventory count\r\n").repeat(20),
        format!("{path}:41:generic dock inspection result\r\n").repeat(20)
    );
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        let catalog = retrieve_catalog(protocol);
        let body = |text: &str, query: &str| {
            catalog_prefix(
                &fixture.render("queue-1", "queue-1", &fixture.wire(text)),
                &catalog,
            )
            .replace("Keep  this", query)
        };
        let mut call = reversible_wire(protocol, &body(&original, "unmatched topic"), &store);
        call["options"]["compressors"] = json!(["search_select"]);
        let untouched = native_wire(&call);
        assert_eq!(
            untouched["output"],
            body(&original, "unmatched topic"),
            "{untouched}"
        );
        let mut call = reversible_wire(protocol, &body(&original, "incident needle"), &store);
        call["options"]["compressors"] = json!(["search_select"]);
        let reply = native_wire(&call);
        assert_eq!(reply["changed"], true, "{protocol}: {reply}");
        let response = reply["output"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(response).unwrap();
        let marked = parsed.pointer(fixture.unit_path).unwrap().as_str().unwrap();
        let frame: Value = serde_json::from_str(marked).unwrap();
        assert!(
            frame["$tf_text_v1"]
                .as_array()
                .unwrap()
                .iter()
                .any(|part| part == &hit)
        );
        assert_eq!(response, body(marked, "incident needle"));
        assert_eq!(reply["receipt"]["retrieval"]["marker_count"], 2);
        let restored =
            tokenfold_core::sdk::restore_json(&json!({"text":marked,"store":store}).to_string())
                .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&restored).unwrap()["output"],
            original
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn table_fold_preserves_provider_envelopes_without_retrieval() {
    let mut table = String::from("warehouse,region,quantity\r\n");
    for row in 0..64 {
        table.push_str(&format!(
            "primary distribution centre at the northern railway station,west,{row}\r\n"
        ));
    }
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        let body = |text: &str| fixture.render("queue-1", "queue-1", &fixture.wire(text));
        let original = body(&table);
        assert_eq!(
            native_request(protocol, &original, json!({}))["output"],
            original
        );
        let reply = native_request(protocol, &original, json!({"compressors":["table_fold"]}));
        assert_eq!(reply["changed"], true, "{protocol}: {reply}");
        let response = reply["output"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(response).unwrap();
        let folded = parsed.pointer(fixture.unit_path).unwrap().as_str().unwrap();
        assert_eq!(response, body(folded));
        assert_eq!(
            tokenfold_core::decode(folded.as_bytes(), tokenfold_core::DecodeFormat::Text).unwrap(),
            table.as_bytes()
        );
        assert_eq!(
            reply["receipt"]["units"][0]["lossless_proof"],
            "text_roundtrip"
        );
    }
}

#[test]
fn structured_tool_results_require_retrieval_and_restore_exact_source_rows() {
    let root =
        std::env::temp_dir().join(format!("tokenfold-structured-tools-{}", std::process::id()));
    let store = json!({"namespace":"sdk","data_dir":root});
    let mut table = String::from("name,region,balance\r\n");
    let mut config = String::from("host = \"localhost\"\r\nport = 5800\r\n");
    for n in 0..180 {
        table.push_str(&format!("customer-{n},south,{n}\r\n"));
        config.push_str(&format!(
            "# explanatory note {n} on deployment and restart procedures\r\n"
        ));
    }
    table.push_str("priority,south,42\r\n");
    config.push_str("retries = 2\r\n");
    let html = format!(
        "<!doctype html><html><body><nav>{}</nav><main><p>Visible text</p></main></body></html>",
        "navigation link\r\n".repeat(180)
    );
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        let catalog = retrieve_catalog(protocol);
        for (id, original) in [
            ("table_select", &table),
            ("config_compact", &config),
            ("html_extract", &html),
        ] {
            let body = |text: &str| {
                fixture
                    .render("queue-1", "queue-1", &fixture.wire(text))
                    .replace("Keep  this", "priority")
            };
            let bare = body(original);
            let mut call = reversible_wire(protocol, &bare, &store);
            call["options"]["compressors"] = json!([id]);
            assert_eq!(native_wire(&call)["output"], bare);
            call["request"] = json!(catalog_prefix(&bare, &catalog));
            let reply = native_wire(&call);
            assert_eq!(reply["changed"], true, "{protocol} {id}: {reply}");
            let response = reply["output"].as_str().unwrap();
            let parsed: Value = serde_json::from_str(response).unwrap();
            let marked = parsed.pointer(fixture.unit_path).unwrap().as_str().unwrap();
            assert_eq!(response, catalog_prefix(&body(marked), &catalog));
            if id == "html_extract" {
                assert!(marked.contains("Visible text"));
                assert!(!marked.contains("navigation link"));
            }
            let restored = tokenfold_core::sdk::restore_json(
                &json!({"text":marked,"store":store}).to_string(),
            )
            .unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&restored).unwrap()["output"],
                *original
            );
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reversible_provider_logs_preserve_diagnostics_and_the_user_wire() {
    let root = std::env::temp_dir().join(format!(
        "tokenfold-provider-log-select-{}",
        std::process::id()
    ));
    let store = json!({"namespace":"sdk","data_dir":root});
    let filler = "INFO: counted inventory at an ordinary station\r\n".repeat(30);
    let summary = "test result: FAILED. 1 passed; 1 failed; 0 ignored";
    let stack = "Traceback (most recent call last):\r\n  File \"dispatch.py\", line 12, in reconcile\r\n    reconcile_stock()\r\nValueError: missing ledger\r\n";
    let relevant = "INFO: printed the reconciliation ledger\r\n";
    let original =
        format!("Compiling dispatch v1.2.3\r\n{filler}{relevant}{filler}{stack}{summary}");
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        let catalog = retrieve_catalog(protocol);
        let bare = fixture.render("queue-1", "queue-1", &fixture.wire(&original));
        let mut without_tool = reversible_wire(protocol, &bare, &store);
        without_tool["options"]["compressors"] = json!(["log_select"]);
        assert_eq!(native_wire(&without_tool)["output"], bare);
        let body = |text: &str| {
            catalog_prefix(
                &fixture.render("queue-1", "queue-1", &fixture.wire(text)),
                &catalog,
            )
            .replace("Keep  this", "reconciliation ledger")
        };
        let mut call = reversible_wire(protocol, &body(&original), &store);
        call["options"]["compressors"] = json!(["log_select"]);
        let reply = native_wire(&call);
        assert_eq!(reply["changed"], true, "{protocol}: {}", reply["error"]);
        let response = reply["output"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(response).unwrap();
        let marked = parsed.pointer(fixture.unit_path).unwrap().as_str().unwrap();
        let frame: Value = serde_json::from_str(marked).unwrap();
        let kept = frame["$tf_text_v1"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect::<String>();
        assert!(
            kept.contains(stack) && kept.contains(summary) && kept.contains(relevant),
            "{protocol}"
        );
        assert_eq!(response, body(marked));
        assert_eq!(reply["receipt"]["units"][0]["kind"], "build_log");
        let restored =
            tokenfold_core::sdk::restore_json(&json!({"text":marked,"store":store}).to_string())
                .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&restored).unwrap()["output"],
            original
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn opted_in_mixed_tool_sections_keep_the_provider_envelope_exact() {
    let data = serde_json::to_string_pretty(&(0..128).collect::<Vec<_>>()).unwrap();
    let prior = format!(
        "Here are the dispatcher inventory snapshot values:\r\n{data}\r\nEnd of inventory."
    );
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        let body = |text: &str| fixture.render("mixed-1", "mixed-1", &fixture.wire(text));
        let result = native_request(
            protocol,
            &body(&prior),
            json!({
                "fidelity":"lossless", "compressors":["mixed_sections"]
            }),
        );
        assert_eq!(result["changed"], true, "{protocol}: {}", result["reason"]);
        let output = result["output"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(output).unwrap();
        let folded = parsed.pointer(fixture.unit_path).unwrap().as_str().unwrap();
        assert!(
            folded.starts_with("__tf_mixed1__\n"),
            "{protocol}: {folded}"
        );
        assert_eq!(output, body(folded));
        assert_eq!(
            tokenfold_core::decode(folded.as_bytes(), tokenfold_core::DecodeFormat::Auto).unwrap(),
            prior.as_bytes()
        );
    }
}

#[test]
fn opted_in_sparse_fold_preserves_provider_wire_and_exact_rows() {
    let rows = (0..24).map(|index| {
        if index % 2 == 0 {
            json!({"inventory_required_queue_record_identifier": index, "inventory_consumer_callback_stage_optional": null})
        } else {
            json!({"warehouse_alternate_pipeline_last_manifest_sequence": u64::MAX, "inventory_required_queue_record_identifier": index})
        }
    }).collect::<Vec<_>>();
    let original = json!({"rows":rows}).to_string();
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        let body = |text: &str| fixture.render("sparse-1", "sparse-1", &fixture.wire(text));
        let reply = native_request(
            protocol,
            &body(&original),
            json!({"fidelity":"lossless","representation":"folded"}),
        );
        assert_eq!(reply["changed"], true, "{protocol}: {}", reply["reason"]);
        let output = reply["output"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(output).unwrap();
        let folded = parsed.pointer(fixture.unit_path).unwrap().as_str().unwrap();
        assert!(folded.contains("__tf_shapes__"));
        assert!(!folded.contains("__tf_dict__"));
        assert_eq!(output, body(folded));
        assert_eq!(
            tokenfold_core::decode(folded.as_bytes(), tokenfold_core::DecodeFormat::Json).unwrap(),
            original.as_bytes()
        );
    }
}

#[test]
fn opted_in_scalar_array_fold_preserves_three_provider_envelopes() {
    let label = "warehouse inventory batch status awaits dispatch queue receipt and maintenance worker confirmation";
    let items = (0..28)
        .flat_map(|id| [json!(label), json!(id)])
        .collect::<Vec<_>>();
    let original = json!({"items":items}).to_string();
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        let body = |text: &str| fixture.render("scalar-1", "scalar-1", &fixture.wire(text));
        let reply = native_request(
            protocol,
            &body(&original),
            json!({"fidelity":"lossless","representation":"folded","compressors":["scalar_array_fold"]}),
        );
        assert_eq!(reply["changed"], true, "{protocol}: {}", reply["reason"]);
        let output = reply["output"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(output).unwrap();
        let folded = parsed.pointer(fixture.unit_path).unwrap().as_str().unwrap();
        assert!(folded.contains("__tf_scalar_groups__"));
        assert_eq!(output, body(folded));
        assert_eq!(
            tokenfold_core::decode(folded.as_bytes(), tokenfold_core::DecodeFormat::Json).unwrap(),
            original.as_bytes()
        );
    }
}

#[test]
fn cross_turn_line_dedup_splices_only_live_tool_results_and_restores_the_request() {
    let shared = (0..20)
        .map(|n| format!("Queue worker {n} recorded the inventory manifest after reconciling today’s scheduled dispatch.\r\n"))
        .collect::<String>();
    let source = format!("First report\n{shared}First footer.");
    let target = format!("Second report\n{shared}Second footer.");
    for (protocol, key, fixture) in [
        ("openai_chat", "messages", &FIXTURES[0]),
        ("anthropic_messages", "messages", &FIXTURES[1]),
        ("openai_responses", "input", &FIXTURES[2]),
    ] {
        let mut first: Value =
            serde_json::from_str(&fixture.render("first", "first", &fixture.wire(&source)))
                .unwrap();
        let second: Value =
            serde_json::from_str(&fixture.render("second", "second", &fixture.wire(&target)))
                .unwrap();
        let items = first[key].as_array_mut().unwrap();
        let target_path = fixture
            .unit_path
            .replacen("/2/", &format!("/{}/", items.len() + 1), 1);
        items.extend(second[key].as_array().unwrap()[1..3].iter().cloned());
        let original = serde_json::to_string_pretty(&first).unwrap();
        let explicit = |frozen| {
            json!({"fidelity":"lossless","compressors":["cross_turn_dedup"],
            "policy":{"frozen_prefix_messages":frozen}})
        };
        let open = native_request(protocol, &original, explicit(1));
        assert_eq!(open["changed"], true, "{protocol}: {open}");
        let output = open["output"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(output).unwrap();
        assert_eq!(
            parsed.pointer(fixture.unit_path).and_then(Value::as_str),
            Some(source.as_str())
        );
        let frame = parsed
            .pointer(&target_path)
            .and_then(Value::as_str)
            .unwrap();
        assert!(frame.contains("[tf-dedup:v=2:ref="));
        assert!(frame.contains("Second report\n") && frame.ends_with("Second footer."));
        assert_eq!(
            tokenfold_adapters::dedup::expand_line_blocks(fixture.format, output.as_bytes())
                .unwrap(),
            original.as_bytes()
        );
        let restore_as = |protocol| {
            serde_json::from_str::<Value>(
                &tokenfold_adapters::sdk::restore_json(
                    &json!({"text":output,"protocol":protocol}).to_string(),
                )
                .unwrap(),
            )
            .unwrap()
        };
        let restored = restore_as(protocol);
        assert!(
            restored["output"].as_str() == Some(original.as_str()),
            "{protocol}: {}",
            restored["error"]
        );
        let wrong = if protocol == "openai_chat" {
            "anthropic_messages"
        } else {
            "openai_chat"
        };
        let mismatched = restore_as(wrong);
        assert_eq!(
            mismatched["error"]["code"], "bad_option",
            "{protocol} decoded as {wrong}"
        );
        assert!(mismatched.get("output").is_none());
        assert!(open["receipt"]["retrieval"].is_null());
        assert_eq!(
            native_request(protocol, &original, explicit(3))["output"],
            original
        );
        assert_eq!(
            native_request(protocol, &original, json!({}))["output"],
            original
        );
    }
}

#[test]
fn provider_restore_dispatch_is_explicit_and_does_not_inherit_query_or_store_authority() {
    use tokenfold_adapters::sdk::{SdkClient, client_restore_json, restore_json};

    let input = r#"{ "messages": [] }"#;
    let client = SdkClient::open(r#"{"defaults":{"query":"missing"}}"#).unwrap();
    let explicit = json!({"text":input,"protocol":"openai_chat"}).to_string();
    let parse = |wire: String| serde_json::from_str::<Value>(&wire).unwrap();
    assert_eq!(
        parse(client_restore_json(&client, &explicit).unwrap())["output"],
        input
    );
    assert_eq!(
        parse(client.restore_json(&explicit).unwrap())["error"]["code"],
        "bad_option"
    );
    for invalid in [
        json!({"text":input,"protocol":"unknown"}),
        json!({"text":input,"protocol":null}),
        json!({"text":input,"protocol":"openai_chat","query":"messages"}),
        json!({"text":input,"protocol":"openai_chat","store":{}}),
        json!({"text":"not a provider request","protocol":"openai_chat"}),
    ] {
        assert_eq!(
            parse(restore_json(&invalid.to_string()).unwrap())["error"]["code"],
            "bad_option"
        );
    }
    for plain in [r#"{ "input":"hello" }"#, r#"{ "instructions":"hello" }"#] {
        let explicit = json!({"text":plain,"protocol":"openai_responses"});
        assert_eq!(
            parse(restore_json(&explicit.to_string()).unwrap())["output"],
            plain
        );
    }
    client.close();
    assert_eq!(
        parse(client_restore_json(&client, &explicit).unwrap())["error"]["code"],
        "closed"
    );
}

#[test]
fn cross_turn_line_dedup_fallback_does_not_disable_ordinary_json_compression() {
    use tokenfold_adapters::observation::compress_observations;
    let plain = "Unique inventory dispatch notice.\nThere are no matching prior tool records.";
    let data = json!({"rows":(0..60).collect::<Vec<_>>()});
    let body = dedup_chat(plain, &serde_json::to_string_pretty(&data).unwrap());
    let policy = |enable| {
        let mut builder = CompressionPolicy::builder().representation(Representation::Json);
        if enable {
            builder = builder.enable("cross_turn_dedup");
        }
        builder.build().unwrap()
    };
    let compact = |policy| {
        compress_observations(
            AdapterFormat::OpenAiChat,
            body.as_bytes(),
            &enabled(),
            &policy,
        )
        .unwrap()
    };
    let ordinary = compact(policy(false));
    assert!(ordinary.bytes.len() < body.len());
    assert_eq!(compact(policy(true)).bytes, ordinary.bytes);
}

#[test]
fn cross_turn_line_dedup_reprepare_keeps_inline_sources_verbatim() {
    let shared =
        "Inventory worker recorded the complete outstanding dispatch count.\r\n".repeat(24);
    let body = dedup_chat(
        &format!("first report\n{shared}ending A"),
        &format!("second report\n{shared}ending B"),
    );
    let initial = native_request(
        "openai_chat",
        &body,
        json!({"compressors":["cross_turn_dedup"]}),
    );
    let framed = initial["output"].as_str().unwrap();
    assert!(framed.contains("[tf-dedup:v=2:ref="));
    let again = native_request(
        "openai_chat",
        framed,
        json!({"compressors":["cross_turn_dedup","line_runs"]}),
    );
    assert_eq!(again["output"], framed);
    assert_eq!(
        tokenfold_adapters::dedup::expand_line_blocks(AdapterFormat::OpenAiChat, framed.as_bytes())
            .unwrap(),
        body.as_bytes()
    );
}

#[test]
fn cross_turn_line_dedup_never_rewrites_git_status_even_with_mixed_sections() {
    let shared = (0..30)
        .map(|n| format!("\tmodified:   tests/inventory_manifest_dispatch_record_{n}.rs\n"))
        .collect::<String>();
    let status =
        |n| format!("On branch main\nChanges to be committed:\n{shared}{{\"summary\":{n}}}\n");
    let original = dedup_chat(&status(1), &status(2));
    let enabled = native_request(
        "openai_chat",
        &original,
        json!({"compressors":["cross_turn_dedup","mixed_sections"]}),
    );
    assert_eq!(enabled["output"], original);
}

#[test]
fn cross_turn_line_dedup_does_not_trust_unlinked_responses_output_names() {
    let shared =
        "Queue reconciled the latest delivery manifest in the dispatch interval.\r\n".repeat(24);
    let orphan = json!({"type":"function_call_output","call_id":"server-side","name":"queue","output":format!("orphan\n{shared}")});
    let call = json!({"type":"function_call","call_id":"local","name":"queue","arguments":"{}"});
    let result = json!({"type":"function_call_output","call_id":"local","output":format!("local\n{shared}")});
    let user = json!({"type":"message","role":"user","content":"Check the current deliveries."});
    for input in [
        vec![&orphan, &user, &call, &result],
        vec![&call, &result, &user, &orphan],
    ] {
        let wire =
            json!({"model":"fixture","previous_response_id":"previous","input":input}).to_string();
        let prepared = native_request(
            "openai_responses",
            &wire,
            json!({"compressors":["cross_turn_dedup"]}),
        );
        assert_eq!(prepared["output"], wire);
    }
}

fn dedup_chat(first: &str, second: &str) -> String {
    json!({"model":"fixture","messages":[
        {"role":"user","content":"Check the inventory."},
        {"role":"assistant","tool_calls":[{"id":"a","type":"function","function":{"name":"queue","arguments":"{}"}}]},
        {"role":"tool","tool_call_id":"a","content":first},
        {"role":"assistant","tool_calls":[{"id":"b","type":"function","function":{"name":"queue","arguments":"{}"}}]},
        {"role":"tool","tool_call_id":"b","content":second}
    ]}).to_string()
}

#[test]
fn reversible_provider_numeric_summary_requires_retrieval_and_keeps_exact_wire() {
    let root =
        std::env::temp_dir().join(format!("tokenfold-provider-numeric-{}", std::process::id()));
    let store = json!({"namespace":"sdk","data_dir":root});
    let samples = (1..=180).map(|n| n * 1_000_003).collect::<Vec<_>>();
    let original = json!({"latency":samples,"unit":"ns"}).to_string();
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        let body = |text: &str| fixture.render("numeric-1", "numeric-1", &fixture.wire(text));
        let catalog = retrieve_catalog(protocol);
        let authorized = |text: &str| catalog_prefix(&body(text), &catalog);
        let bare = body(&original);
        let mut call = reversible_wire(protocol, &bare, &store);
        call["options"]["compressors"] = json!(["json_numeric_summary"]);
        let no_tool = native_wire(&call);
        assert_eq!(no_tool["output"], bare, "{protocol}: {no_tool}");
        assert!(no_tool["receipt"]["retrieval"].is_null());
        if protocol == "openai_chat" {
            assert!(!root.exists());
        }

        call["request"] = json!(authorized(&original));
        let reply = native_wire(&call);
        assert_eq!(reply["changed"], true, "{protocol}: {reply}");
        let output = reply["output"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(output).unwrap();
        let summary = parsed.pointer(fixture.unit_path).unwrap().as_str().unwrap();
        assert!(summary.contains("$tf_numeric_summary_v1"));
        assert_eq!(output, authorized(summary));
        assert_eq!(reply["receipt"]["retrieval"]["marker_count"], 1);
        let restored =
            tokenfold_core::sdk::restore_json(&json!({"text":summary,"store":store}).to_string())
                .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&restored).unwrap()["output"],
            original
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reversible_mixed_tool_sections_require_the_store_and_keep_provider_wire() {
    let root =
        std::env::temp_dir().join(format!("tokenfold-provider-mixed-{}", std::process::id()));
    let store = json!({"namespace":"sdk","data_dir":root});
    let fence = "```rust\r\nfn example() {}\r\n```\r\n";
    let diagnostic = "ERROR: reconciliation failed in staging\r\n    caller remains visible\r\n";
    let log =
        "INFO: ordinary queue work fetched inventory from its dispatch worker staging area\r\n"
            .repeat(22);
    let scope =
        " old context outside the failure handler and its surrounding relevant source lines\r\n"
            .repeat(10);
    let patch = format!(
        "--- a/worker.rs\r\n+++ b/worker.rs\r\n@@ -1,21 +1,21 @@\r\n{scope}-old handler\r\n+new handler\r\n{scope}"
    );
    let original = format!(
        "{fence}Compiling queue v0.6.7\r\n{log}{diagnostic}test result: FAILED. 1 failed\r\n{patch}end"
    );
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        let bare = fixture.render("mixed-1", "mixed-1", &fixture.wire(&original));
        let mut refused = reversible_wire(protocol, &bare, &store);
        refused["options"]["compressors"] = json!(["mixed_sections"]);
        let no_retrieve = native_wire(&refused);
        assert!(!no_retrieve["output"].as_str().unwrap().contains("$tf_ref"));
        if protocol == "openai_chat" {
            assert!(!root.exists());
        }

        let catalog = retrieve_catalog(protocol);
        let body = |text: &str| {
            catalog_prefix(
                &fixture.render("mixed-1", "mixed-1", &fixture.wire(text)),
                &catalog,
            )
        };
        refused["request"] = json!(body(&original));
        let reply = native_wire(&refused);
        assert_eq!(reply["changed"], true, "{protocol}: {}", reply["reason"]);
        let wire = reply["output"].as_str().unwrap();
        let response: Value = serde_json::from_str(wire).unwrap();
        let marked = response
            .pointer(fixture.unit_path)
            .unwrap()
            .as_str()
            .unwrap();
        assert!(
            marked.contains("$tf_ref"),
            "{protocol}: expected committed references"
        );
        assert_eq!(wire, body(marked));
        let restored =
            tokenfold_core::sdk::restore_json(&json!({"text":marked,"store":store}).to_string())
                .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&restored).unwrap()["output"],
            original
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reversible_provider_terminal_cleanup_preserves_diagnostics_and_the_envelope() {
    let root = std::env::temp_dir().join(format!(
        "tokenfold-provider-terminal-{}",
        std::process::id()
    ));
    let store = json!({"namespace":"sdk","data_dir":root});
    let noise = (0..24).map(|i| format!(
        "\x1b]2;building dispatch platform component package number {i}\x07\x1b[?25l\x1b[?25h\r\n"
    )).collect::<String>();
    let error = "error: inventory database unavailable\r\n";
    let original = format!("   Compiling dispatch v1.2.3\r\n{noise}{error}test result: FAILED");
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        let catalog = retrieve_catalog(protocol);
        let body = |text: &str| {
            catalog_prefix(
                &fixture.render("queue-1", "queue-1", &fixture.wire(text)),
                &catalog,
            )
        };
        let mut call = reversible_wire(protocol, &body(&original), &store);
        call["options"]["compressors"] = json!(["terminal_cleanup"]);
        let reply = native_wire(&call);
        assert_eq!(reply["changed"], true, "{protocol}: {reply}");
        let response = reply["output"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(response).unwrap();
        let marked = parsed.pointer(fixture.unit_path).unwrap().as_str().unwrap();
        assert!(
            marked.contains("$tf_ref") && marked.contains("inventory database unavailable"),
            "{protocol}"
        );
        assert_eq!(response, body(marked));
        let restored =
            tokenfold_core::sdk::restore_json(&json!({"text":marked,"store":store}).to_string())
                .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&restored).unwrap()["output"],
            original
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reversible_provider_diff_preserves_the_envelope_and_exact_patch() {
    let root = std::env::temp_dir().join(format!(
        "tokenfold-provider-diff-select-{}",
        std::process::id()
    ));
    let store = json!({"namespace":"sdk","data_dir":root});
    let context =
        " // generic dispatch configuration and comments before the current branch\n".repeat(20);
    let change = "-queue(old_path);\n+queue(fast_path);\n";
    let original = format!(
        "--- a/dispatch.rs\n+++ b/dispatch.rs\n@@ -1,41 +1,41 @@\n{context}{change}{context}"
    );
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        let catalog = retrieve_catalog(protocol);
        let body = |text: &str| {
            catalog_prefix(
                &fixture.render("queue-1", "queue-1", &fixture.wire(text)),
                &catalog,
            )
        };
        let mut call = reversible_wire(protocol, &body(&original), &store);
        call["options"]["compressors"] = json!(["diff_select"]);
        let reply = native_wire(&call);
        assert_eq!(reply["changed"], true, "{protocol}: {}", reply["error"]);
        let output = reply["output"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(output).unwrap();
        let marked = parsed.pointer(fixture.unit_path).unwrap().as_str().unwrap();
        let frame: Value = serde_json::from_str(marked).unwrap();
        assert!(
            frame["$tf_text_v1"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .any(|part| part.contains(change))
        );
        assert_eq!(output, body(marked));
        assert_eq!(reply["receipt"]["units"][0]["kind"], "diff");
        let restored =
            tokenfold_core::sdk::restore_json(&json!({"text":marked,"store":store}).to_string())
                .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&restored).unwrap()["output"],
            original
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn mixed_reversible_tool_result_publishes_each_marker_with_its_actual_producer() {
    use tokenfold_core::retrieval_store::{RetrievalOutcome, RetrievalStore};

    let root =
        std::env::temp_dir().join(format!("tokenfold-mixed-provider-{}", std::process::id()));
    let rows = reversible_rows().to_string();
    let filler = "The port staff checks inventory before dispatch. ".repeat(36);
    let prose =
        format!("# Dispatch\nIntro.\n{filler}The retry delay is seven seconds. {filler}\nEnd.\n");
    let content = json!([{ "type":"text", "text":rows }, { "type":"text", "text":prose }]);
    let body = catalog_prefix(
        &FIXTURES[0]
            .render("mixed", "mixed", &content.to_string())
            .replace("Keep  this", "What is the retry delay?"),
        &retrieve_catalog("openai_chat"),
    );
    let blocked = root.join("blocked");
    std::fs::create_dir_all(&blocked).unwrap();
    std::fs::write(blocked.join("retrieve"), b"not a directory").unwrap();
    let no_store = json!({"namespace":"sdk", "data_dir":blocked});
    let refused = native_wire(&reversible_wire("openai_chat", &body, &no_store));
    assert_eq!(refused["output"], body);
    assert!(refused["receipt"]["retrieval"].is_null());

    let store = json!({"namespace":"sdk", "data_dir":root});
    let decision = native_wire(&reversible_wire("openai_chat", &body, &store));
    let output: Value = serde_json::from_str(decision["output"].as_str().unwrap()).unwrap();
    let parts = output
        .pointer("/messages/2/content")
        .unwrap()
        .as_array()
        .unwrap();
    for (part, (key, producer, original)) in parts.iter().zip([
        ("rows", "json_prune", rows.as_str()),
        ("$tf_text_v1", "text_select", prose.as_str()),
    ]) {
        let text = part["text"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(text).unwrap();
        let hash = parsed[key]
            .as_array()
            .unwrap()
            .iter()
            .find_map(|part| part["$tf_ref"]["hash"].as_str())
            .unwrap();
        let evidence = RetrievalStore::filesystem(root.join("retrieve"));
        let RetrievalOutcome::Found(found) =
            evidence.retrieve_with_metadata_authorized(hash, "sdk", &["sdk".into()], None)
        else {
            panic!("missing committed {producer} evidence");
        };
        assert_eq!(found.strategies.len(), 1);
        assert_eq!(found.strategies[0].id, producer);
        let restored =
            tokenfold_core::sdk::restore_json(&json!({"text":text,"store":store}).to_string())
                .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&restored).unwrap()["output"],
            original
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn explicit_local_reversible_formats_match_sdk_markers_and_restore_exact_rows() {
    use tokenfold_core::{Fidelity, InputFormat, budget::PruningPolicy};

    let root = std::env::temp_dir().join(format!(
        "tokenfold-local-provider-parity-{}",
        std::process::id()
    ));
    let sdk_store = json!({"data_dir":root.join("sdk"),"namespace":"sdk"});
    let local_store = json!({"data_dir":root.join("local"),"namespace":"sdk"});
    let original = reversible_rows().to_string();
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        let raw = catalog_prefix(
            &fixture.render("queue-1", "queue-1", &fixture.wire(&original)),
            &retrieve_catalog(protocol),
        );
        let sdk = native_wire(&reversible_wire(protocol, &raw, &sdk_store));
        let policy = CompressionPolicy::builder()
            .fidelity(Fidelity::Reversible)
            .representation(Representation::Json)
            .pruning(PruningPolicy {
                keep_ratio: Some(0.4),
                preserve_paths: Vec::new(),
                retrieval_store: Some(root.join("local/retrieve")),
                retrieval_namespace: Some("sdk".into()),
            })
            .build()
            .unwrap();
        let input = tokenfold_core::CompressionInput {
            format: if protocol == "anthropic_messages" {
                InputFormat::AnthropicJson
            } else {
                InputFormat::OpenAiJson
            },
            bytes: raw.into_bytes(),
        };
        let local = tokenfold_adapters::observation::compress_local(input, &policy, "cli").unwrap();
        let expected = sdk["output"].as_str().unwrap();
        assert!(
            local.bytes == expected.as_bytes(),
            "{protocol}: byte mismatch"
        );
        let receipt = serde_json::to_value(&local.report).unwrap();
        assert_eq!(
            receipt["feature_digest"], sdk["receipt"]["feature_digest"],
            "{protocol}"
        );
        assert_eq!(
            receipt["retrieval"], sdk["receipt"]["retrieval"],
            "{protocol}"
        );
        let parsed: Value = serde_json::from_slice(&local.bytes).unwrap();
        let marked = parsed.pointer(fixture.unit_path).unwrap().as_str().unwrap();
        assert!(marked.contains("$tf_ref"), "{protocol}");
        let restored = tokenfold_core::sdk::restore_json(
            &json!({"text":marked,"store":local_store}).to_string(),
        )
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&restored).unwrap()["output"],
            original,
            "{protocol}"
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn explicit_local_reversible_provider_keeps_baseline_on_mask_preview_hard_miss_and_full_store() {
    use tokenfold_core::{Fidelity, budget::PruningPolicy};
    let fixture = &FIXTURES[0];
    let body = catalog_prefix(
        &fixture
            .render(
                "queue-1",
                "queue-1",
                &fixture.wire(&reversible_rows().to_string()),
            )
            .replace("\"fixture\"", "\"gpt-4o\""),
        &retrieve_catalog("openai_chat"),
    );
    let root = std::env::temp_dir().join(format!(
        "tokenfold-local-provider-refusal-{}",
        std::process::id()
    ));
    let canary = format!("ghp_{}", "Ab3".repeat(12));
    let mut hard_target = 0;
    for (preview, hard, quota, label) in [
        (true, false, None, "preview"),
        (false, true, None, "hard"),
        (false, false, Some(1), "quota"),
        (false, false, None, "mask"),
    ] {
        let store = root.join(label);
        let mut builder = CompressionPolicy::builder()
            .fidelity(Fidelity::Reversible)
            .representation(Representation::Json)
            .preview(preview)
            .retrieval_max_store_bytes(quota)
            .pruning(PruningPolicy {
                keep_ratio: Some(0.4),
                preserve_paths: Vec::new(),
                retrieval_store: Some(store.clone()),
                retrieval_namespace: Some("sdk".into()),
            });
        if hard {
            builder = builder.target_tokens(hard_target).require_target(true);
        }
        let wire = if label == "mask" {
            body.replace("Keep  this", &canary)
        } else {
            body.clone()
        };
        let input = tokenfold_core::CompressionInput::openai_json(wire.into_bytes());
        let local = tokenfold_adapters::observation::compress_local(
            input,
            &builder.build().unwrap(),
            "cli",
        )
        .unwrap();
        if label == "mask" {
            let text = std::str::from_utf8(&local.bytes).unwrap();
            assert!(!text.contains(&canary) && !text.contains("$tf_ref"));
            assert!(local.report.redaction_applied());
        } else {
            assert!(
                local.bytes == body.as_bytes(),
                "{label}: unexpectedly emitted a candidate"
            );
        }
        if preview {
            assert!(
                local.report.saved_tokens > 0,
                "preview did not evaluate the candidate"
            );
            hard_target = local.report.compressed_tokens - 1;
            assert!(hard_target > local.report.budget.as_ref().unwrap().protected_floor);
        }
        assert!(local.report.retrieval.is_none(), "{label}");
        if quota.is_some() {
            assert_eq!(
                local
                    .report
                    .bypass
                    .as_ref()
                    .map(|bypass| bypass.reason.as_str()),
                Some("store_unavailable")
            );
        }
        assert!(
            !std::fs::read_dir(store.join("sdk"))
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .any(|entry| entry.path().extension().is_some_and(|ext| ext == "bin")),
            "{label}: published an original"
        );
    }
    if root.exists() {
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn local_reversible_session_refusal_rolls_back_the_entire_row_batch() {
    use std::time::Duration;
    use tokenfold_adapters::{observation::compress_local_in_session, session::SessionLedger};
    use tokenfold_core::{Fidelity, budget::PruningPolicy};

    let fixture = &FIXTURES[0];
    let raw = catalog_prefix(
        &fixture.render("a", "a", &fixture.wire(&reversible_rows().to_string())),
        &retrieve_catalog("openai_chat"),
    );
    let root = std::env::temp_dir().join(format!(
        "tokenfold-local-session-rollback-{}",
        std::process::id()
    ));
    std::fs::create_dir(&root).unwrap();
    let ledger_path = root.join("ledger.json");
    let ledger = SessionLedger::open_persistent(&ledger_path, Duration::from_secs(60), 8).unwrap();
    // Force the ledger's atomic replacement to fail while the evidence store is healthy.
    std::fs::create_dir(&ledger_path).unwrap();
    let store = root.join("restore");
    let policy = CompressionPolicy::builder()
        .fidelity(Fidelity::Reversible)
        .representation(Representation::Json)
        .pruning(PruningPolicy {
            keep_ratio: Some(0.4),
            preserve_paths: Vec::new(),
            retrieval_store: Some(store.clone()),
            retrieval_namespace: Some("sdk".into()),
        })
        .build()
        .unwrap();
    let input = tokenfold_core::CompressionInput::openai_json(raw.as_bytes().to_vec());
    let result =
        compress_local_in_session(input, &policy, "local", Some((&ledger, "one"))).unwrap();
    assert!(
        result.bytes == raw.as_bytes(),
        "failed ledger emitted a reversible candidate"
    );
    assert!(result.report.retrieval.is_none());
    assert_eq!(
        result
            .report
            .bypass
            .as_ref()
            .map(|bypass| bypass.reason.as_str()),
        Some("session_unavailable")
    );
    assert!(
        !std::fs::read_dir(store.join("sdk"))
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .any(|entry| entry.path().extension().is_some_and(|ext| ext == "bin")),
        "failed ledger left a published original"
    );
    assert!(ledger.is_empty());
    drop(ledger);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn local_reversible_session_leaves_hard_target_publication_to_the_caller() {
    use std::time::Duration;
    use tokenfold_adapters::{observation::compress_local_in_session, session::SessionLedger};
    use tokenfold_core::{Fidelity, budget::PruningPolicy};

    let fixture = &FIXTURES[0];
    let raw = catalog_prefix(
        &fixture
            .render("a", "a", &fixture.wire(&reversible_rows().to_string()))
            .replace("\"fixture\"", "\"gpt-4o\""),
        &retrieve_catalog("openai_chat"),
    );
    let root = std::env::temp_dir().join(format!(
        "tokenfold-local-session-hard-target-{}",
        std::process::id()
    ));
    let builder = || {
        CompressionPolicy::builder()
            .fidelity(Fidelity::Reversible)
            .representation(Representation::Json)
            .pruning(PruningPolicy {
                keep_ratio: Some(0.4),
                preserve_paths: Vec::new(),
                retrieval_store: Some(root.clone()),
                retrieval_namespace: Some("sdk".into()),
            })
    };
    let request = || tokenfold_core::CompressionInput::openai_json(raw.as_bytes().to_vec());
    let preview = compress_local_in_session(
        request(),
        &builder().preview(true).build().unwrap(),
        "local",
        None,
    )
    .unwrap();
    assert!(preview.report.estimator.is_exact && preview.report.saved_tokens > 0);
    let policy = builder()
        .target_tokens(preview.report.compressed_tokens)
        .require_target(true)
        .build()
        .unwrap();
    let ledger = SessionLedger::new(Duration::from_secs(60), 8);
    let result =
        compress_local_in_session(request(), &policy, "local", Some((&ledger, "one"))).unwrap();
    assert!(
        ledger.is_empty(),
        "committed before the caller's publication gate"
    );
    assert!(result.report.retrieval.is_none());
    assert!(!root.exists());
}

#[test]
fn reversible_provider_publication_failure_keeps_its_policy_fingerprint() {
    let root = std::env::temp_dir().join(format!(
        "tokenfold-sdk-provider-store-failure-{}",
        std::process::id()
    ));
    let blocked = root.join("not-a-directory");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(&blocked, b"do not replace").unwrap();
    let ready_store = json!({"data_dir":root,"namespace":"sdk"});
    let blocked_store = json!({"data_dir":blocked,"namespace":"sdk"});
    let original = reversible_rows().to_string();
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        let body = catalog_prefix(
            &fixture.render("queue-1", "queue-1", &fixture.wire(&original)),
            &retrieve_catalog(protocol),
        );
        let published = native_wire(&reversible_wire(protocol, &body, &ready_store));
        assert!(
            published["receipt"]["retrieval"]["marker_count"]
                .as_u64()
                .unwrap()
                > 0
        );
        let fallback = native_wire(&reversible_wire(protocol, &body, &blocked_store));
        assert_eq!(fallback["output"], body, "{protocol}");
        assert_eq!(fallback["reason"], "store_unavailable", "{protocol}");
        assert_eq!(
            fallback["tokens_before"], fallback["tokens_after"],
            "{protocol}"
        );
        assert!(fallback["receipt"]["retrieval"].is_null(), "{protocol}");
        assert!(fallback["receipt"]["units"].is_null(), "{protocol}");
        let digest = &published["receipt"]["feature_digest"];
        assert_eq!(digest.as_str().unwrap().len(), 64, "{protocol}");
        assert_eq!(&fallback["receipt"]["feature_digest"], digest, "{protocol}");
    }
    assert_eq!(std::fs::read(blocked).unwrap(), b"do not replace");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn retrieval_tool_results_stay_byte_exact() {
    let root = std::env::temp_dir().join(format!(
        "tokenfold-sdk-retrieve-reply-{}",
        std::process::id()
    ));
    let store = json!({"data_dir":root});
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        let body = catalog_prefix(
            &fixture.render(
                "retrieve-1",
                "retrieve-1",
                &fixture.wire(&serde_json::to_string_pretty(&reversible_rows()).unwrap()),
            ),
            &retrieve_catalog(protocol),
        )
        .replace("\"queue\"", "\"tokenfold_retrieve\"");
        let reply = native_wire(&reversible_wire(protocol, &body, &store));
        let wrote = root.exists();
        if wrote {
            std::fs::remove_dir_all(&root).unwrap();
        }
        assert!(!wrote, "{protocol} persisted a retrieval reply");
        assert!(
            reply["output"].as_str() == Some(&body),
            "{protocol} rewrote a retrieval reply"
        );
        assert_eq!(
            reply["receipt"]["units"][0]["skip_reason"],
            "retrieve_loop_guard"
        );
        let proxy = compress_observations_with_receipts(
            fixture.format,
            body.as_bytes(),
            &enabled(),
            &lossless(),
            None,
        )
        .unwrap();
        assert!(
            proxy.outcome.bytes == body.as_bytes(),
            "{protocol} proxy rewrote a retrieval reply"
        );
    }
}

#[test]
fn ordinary_sdk_tool_results_that_match_stored_originals_stay_byte_exact() {
    use tokenfold_core::retrieval_store::RetrievalStore;

    let root = std::env::temp_dir().join(format!(
        "tokenfold-provider-stored-guard-{}",
        std::process::id()
    ));
    let content = serde_json::to_string_pretty(&reversible_rows()).unwrap();
    let store = RetrievalStore::filesystem(root.join("retrieve"));
    store.store(content.as_bytes(), "sdk", None).unwrap();
    let fixture = &FIXTURES[0];
    let protocol = "openai_chat";
    let body = catalog_prefix(
        &fixture.render("queue-1", "queue-1", &fixture.wire(&content)),
        &retrieve_catalog(protocol),
    );
    let decision = native_wire(&reversible_wire(
        protocol,
        &body,
        &json!({"namespace":"sdk","data_dir":root}),
    ));
    std::fs::remove_dir_all(root).unwrap();
    assert!(
        decision["output"].as_str() == Some(&body),
        "a stored result was rewritten"
    );
    assert_eq!(
        decision["receipt"]["units"][0]["skip_reason"],
        "stored_original"
    );
    assert!(decision["receipt"]["retrieval"].is_null());
}

#[test]
fn unresolved_responses_output_stays_inline_with_a_retrieval_tool() {
    let root = std::env::temp_dir().join(format!(
        "tokenfold-sdk-unknown-retrieve-reply-{}",
        std::process::id()
    ));
    let store = json!({"data_dir":root});
    let protocol = "openai_responses";
    let body = catalog_prefix(
        &json!({
            "model": "fixture", "previous_response_id": "resp_fixture",
            "input": [{"type":"function_call_output", "call_id":"unknown",
                "output":serde_json::to_string_pretty(&reversible_rows()).unwrap()}]
        })
        .to_string(),
        &retrieve_catalog(protocol),
    );
    let reply = native_wire(&reversible_wire(protocol, &body, &store));
    let wrote = root.exists();
    if wrote {
        std::fs::remove_dir_all(&root).unwrap();
    }
    assert!(!wrote, "an unresolved result was persisted");
    assert!(
        reply["output"].as_str() == Some(&body),
        "an unresolved result was rewritten"
    );
    assert_eq!(reply["reason"], "no_eligible_result");
}

#[test]
fn reversible_request_publishes_nothing_for_observe_hard_or_host_refusal() {
    let root = std::env::temp_dir().join(format!(
        "tokenfold-provider-no-publication-{}",
        std::process::id()
    ));
    let store = json!({"data_dir":root});
    let protocol = "openai_chat";
    let fixture = &FIXTURES[0];
    let body = catalog_prefix(
        &fixture.render(
            "queue-1",
            "queue-1",
            &fixture.wire(&reversible_rows().to_string()),
        ),
        &retrieve_catalog(protocol),
    )
    .replace("\"fixture\"", "\"gpt-4o-2024-08-06\"");
    let mut wire = reversible_wire(protocol, &body, &store);
    wire["options"]["mode"] = json!("observe");
    let preview = native_wire(&wire);
    assert_eq!(preview["output"], body);
    assert!(preview["would_save"].as_u64().unwrap() > 0);
    assert!(preview["receipt"]["retrieval"].is_null());
    assert!(!root.exists());

    wire["options"]["mode"] = json!("optimize");
    wire["options"]["require_target"] = json!(true);
    wire["options"]["target_tokens"] = json!(1);
    let refusal = native_wire(&wire);
    assert_eq!(refusal["error"]["code"], "unmet");
    assert!(refusal.get("output").is_none());
    assert!(refusal["error"]["receipt"]["retrieval"].is_null());
    assert!(!root.exists());

    wire["options"]["target_tokens"] = json!(2500);
    let mut session =
        tokenfold_adapters::sdk::begin_prepare(&wire.to_string(), "test", true).unwrap();
    let candidate: Value = serde_json::from_str(
        &session
            .step(r#"{"candidate_id":1,"counter_id":"test","tokens":3000,"basis":"exact"}"#)
            .unwrap(),
    )
    .unwrap();
    assert!(candidate["payload"].as_str().unwrap().contains("$tf_ref"));
    session
        .step(r#"{"candidate_id":2,"counter_id":"test","tokens":2600,"basis":"exact"}"#)
        .unwrap();
    assert!(!root.exists());
    let refusal: Value = serde_json::from_str(&session.finish().unwrap()).unwrap();
    assert_eq!(refusal["error"]["code"], "unmet");
    assert!(refusal.get("output").is_none());
    assert!(refusal["error"]["receipt"]["retrieval"].is_null());
    assert!(!root.exists());
}

#[test]
fn reversible_request_keeps_screened_tool_bytes_inline() {
    let root = std::env::temp_dir().join(format!(
        "tokenfold-provider-secret-inline-{}",
        std::process::id()
    ));
    let store = json!({"data_dir":root});
    let protocol = "openai_chat";
    let fixture = &FIXTURES[0];
    let mut original = reversible_rows();
    let canary = format!("ghp_{}", "A".repeat(36));
    original["credential"] = json!(canary);
    let body = catalog_prefix(
        &fixture.render("queue-1", "queue-1", &fixture.wire(&original.to_string())),
        &retrieve_catalog(protocol),
    );
    let reply = native_wire(&reversible_wire(protocol, &body, &store));
    assert!(
        reply["output"].as_str() == Some(&body),
        "screened tool bytes changed"
    );
    assert_eq!(
        reply["receipt"]["units"][0]["skip_reason"],
        "secret_detected"
    );
    assert!(reply["receipt"]["retrieval"].is_null());
    assert!(!reply["receipt"].to_string().contains(&canary));
    assert!(!root.exists());
}

#[test]
fn reversible_request_target_does_not_prune_earlier_turns() {
    let root = std::env::temp_dir().join(format!(
        "tokenfold-sdk-provider-target-prefix-{}",
        std::process::id()
    ));
    let store = json!({"data_dir":root});
    let protocol = "openai_chat";
    let original = reversible_rows().to_string();
    let mut latest = reversible_rows();
    latest["rows"][0]["detail"] = json!("new result body ".repeat(44));
    let recent = latest.to_string();
    let body = json!({
        "model":"gpt-4o-2024-08-06",
        "tools":serde_json::from_str::<Value>(&retrieve_catalog(protocol)).unwrap(),
        "messages":[
            {"role":"assistant","tool_calls":[{"id":"old","type":"function","function":{"name":"queue","arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"old","content":original},
            {"role":"assistant","tool_calls":[{"id":"new","type":"function","function":{"name":"queue","arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"new","content":recent},
        ]
    }).to_string();
    let mut wire = reversible_wire(protocol, &body, &store);
    wire["options"] = json!({"fidelity":"reversible","target_tokens":1});
    let decision = native_wire(&wire);
    let value: Value = serde_json::from_str(decision["output"].as_str().unwrap()).unwrap();
    assert_eq!(value["messages"][1]["content"], original);
    let candidate = value["messages"][3]["content"].as_str().unwrap();
    assert!(candidate.contains("$tf_ref"));
    assert!(
        decision["receipt"]["retrieval"]["marker_count"]
            .as_u64()
            .unwrap()
            > 0
    );
    let restored =
        tokenfold_core::sdk::restore_json(&json!({"text":candidate,"store":store}).to_string())
            .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&restored).unwrap()["output"],
        recent
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn sdk_cache_replay_changes_only_the_fresh_tool_result() {
    let source = r#"{ "rows" : [ 1, 2, 3, 4, 5 ] }"#;
    let compact = r#"{"rows":[1,2,3,4,5]}"#;
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        let key = if protocol == "openai_responses" {
            "input"
        } else {
            "messages"
        };
        let fresh: Value =
            serde_json::from_str(&fixture.render("fresh", "fresh", &fixture.wire(source))).unwrap();
        for (earlier, options) in [(compact, json!({})), (source, json!({"target_tokens":1}))] {
            let mut history: Value =
                serde_json::from_str(&fixture.render("earlier", "earlier", &fixture.wire(earlier)))
                    .unwrap();
            history[key]
                .as_array_mut()
                .unwrap()
                .extend(fresh[key].as_array().unwrap().iter().cloned());
            let wire = history.to_string();
            let reply = native_request(protocol, &wire, options.clone());
            assert_eq!(reply["changed"], true, "{protocol} {options}: {reply}");
            let (prefix, suffix) = wire.rsplit_once(&fixture.wire(source)).unwrap();
            assert_eq!(
                reply["output"],
                format!("{prefix}{}{suffix}", fixture.wire(compact)),
                "{protocol} {options}: bytes outside the fresh tool text changed"
            );
            let fixed = native_request(protocol, reply["output"].as_str().unwrap(), options);
            assert_eq!(fixed["changed"], false, "{protocol}");
            assert_eq!(fixed["output"], reply["output"]);
        }
    }
}

#[test]
fn native_provider_freeze_keeps_wire_prefix_on_all_three_protocols() {
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        let body = fixture.render(
            "queue-1",
            "queue-1",
            &fixture.wire(r#"{ "rows" : [ 1, 2, 3, 4, 5 ] }"#),
        );
        let open = native_request(protocol, &body, json!({}));
        assert_ne!(
            open["output"], body,
            "fixture must qualify without a freeze ({protocol})"
        );
        let frozen = native_request(
            protocol,
            &body,
            json!({"policy":{"frozen_prefix_messages":3}}),
        );
        assert_eq!(frozen["output"], body, "{protocol}");
        assert_ne!(
            open["receipt"]["feature_digest"], frozen["receipt"]["feature_digest"],
            "{protocol}"
        );
    }
}

#[test]
fn reversible_frozen_prefix_requires_a_predeclared_retrieval_tool() {
    use std::time::Instant;
    use tokenfold_adapters::{observation::plan_reversible_forwarding, tools::retrieve_tool};
    use tokenfold_core::{
        Fidelity,
        budget::{PruningPolicy, RolePolicy},
    };

    let fixture = &FIXTURES[0];
    let policy = CompressionPolicy::builder()
        .fidelity(Fidelity::Reversible)
        .role_policy(RolePolicy {
            frozen_prefix_messages: 1,
            ..Default::default()
        })
        .representation(Representation::Json)
        .pruning(PruningPolicy {
            keep_ratio: Some(0.4),
            preserve_paths: Vec::new(),
            retrieval_store: None,
            retrieval_namespace: None,
        })
        .build()
        .unwrap();
    let body = fixture.render(
        "queue-1",
        "queue-1",
        &fixture.wire(&reversible_rows().to_string()),
    );
    let plan = |input: &str| {
        plan_reversible_forwarding(fixture.format, input.as_bytes(), &policy, Instant::now())
            .unwrap_or_else(|_| panic!("failed to plan frozen prefix"))
    };
    let refused = plan(&body);
    assert!(refused.originals.is_empty() && refused.candidate.is_none());

    let tool = retrieve_tool(fixture.format).unwrap();
    let declared = catalog_prefix(&body, &format!("[ {tool} ]"));
    let prepared = plan(&declared);
    assert!(
        !prepared.originals.is_empty(),
        "fresh content still qualifies with a stable catalog"
    );
    let (candidate, _) = prepared.candidate.unwrap();
    let candidate = std::str::from_utf8(&candidate).unwrap();
    assert!(candidate.contains(&format!("[ {tool} ]")));
    assert!(candidate.contains(&serde_json::to_string("Keep  this").unwrap()));
}

#[test]
fn native_prepare_request_changes_only_the_explicit_tool_span_and_replays() {
    for (protocol, fixture) in ["openai_chat", "anthropic_messages", "openai_responses"]
        .into_iter()
        .zip(&FIXTURES)
    {
        let body = fixture.render(
            "queue-1",
            "queue-1",
            &fixture.wire(r#"{ "rows" : [ 1, 2, 3, 4, 5 ] }"#),
        );
        let expected = fixture.render(
            "queue-1",
            "queue-1",
            &fixture.wire(r#"{"rows":[1,2,3,4,5]}"#),
        );
        let reply = native_request(protocol, &body, json!({}));
        assert_eq!(reply["output"], expected, "{protocol}");
        assert_eq!(reply["receipt"]["units"][0]["path"], fixture.unit_path);
        assert_eq!(reply["receipt"]["units"][0]["route"], fixture.route);
        assert!(reply["receipt"]["feature_digest"].is_string());
        assert_eq!(reply["receipt"]["original_tokens"], reply["tokens_before"]);
        assert_eq!(reply["receipt"]["compressed_tokens"], reply["tokens_after"]);
        let repeat = native_request(protocol, &expected, json!({}));
        assert_eq!(repeat["output"], expected);
        assert_eq!(repeat["changed"], false);
        let observe = native_request(protocol, &body, json!({"mode":"observe"}));
        assert_eq!(observe["output"], body);
        assert_eq!(observe["would_save"], reply["saved"]);
        assert_eq!(observe["saved"], 0);
        assert!(observe["receipt"].get("units").is_none());
    }
}

#[test]
fn shared_provider_goldens_match_the_direct_adapter_and_native_receipt_units() {
    use tokenfold_core::report::UnitReport;

    let fixtures = [
        include_str!("../../../tests/fixtures/sdk-prepare/requests.json"),
        include_str!("../../../tests/fixtures/sdk-prepare/gemini.json"),
    ]
    .into_iter()
    .flat_map(|source| serde_json::from_str::<Vec<Value>>(source).unwrap());
    for item in fixtures {
        let call = &item["call"];
        let label = item["name"].as_str().unwrap();
        let body = call["request"].as_str().unwrap().as_bytes();
        let format = match call["protocol"].as_str().unwrap() {
            "openai_chat" => AdapterFormat::OpenAiChat,
            "anthropic_messages" => AdapterFormat::AnthropicMessages,
            "openai_responses" => AdapterFormat::OpenAiResponses,
            "gemini_generate" => AdapterFormat::GeminiGenerateContent,
            protocol => panic!("missing direct adapter for {protocol}"),
        };
        let direct =
            compress_observations_with_receipts(format, body, &enabled(), &lossless(), None)
                .unwrap();
        let prepared = native_wire(call);
        for (key, value) in item["expected"].as_object().unwrap() {
            assert_eq!(&prepared[key], value, "{label}: {key}");
        }
        assert_eq!(
            direct.outcome.disposition,
            Disposition::Compressed,
            "{label}"
        );
        assert_eq!(
            direct.outcome.bytes,
            prepared["output"].as_str().unwrap().as_bytes(),
            "{label}"
        );
        let mut native_units: Vec<UnitReport> =
            serde_json::from_value(prepared["receipt"]["units"].clone()).unwrap();
        assert_eq!(native_units.len(), 1, "{label}");
        let mut direct_units = direct.units;
        for unit in native_units.iter_mut().chain(&mut direct_units) {
            unit.elapsed_micros = 0;
        }
        assert_eq!(native_units, direct_units, "{label}");
        assert_eq!(
            native_units[0].lossless_proof.as_deref(),
            Some("json_whitespace_only"),
            "{label}"
        );
    }
}

#[test]
fn anthropic_local_preview_reports_system_dates_without_editing_the_wire() {
    use std::time::{Duration, Instant};
    use tokenfold_adapters::observation::compress_local_in_session_with_shape;
    use tokenfold_core::{CompressionInput, Fidelity, InputFormat, TokenFoldError};

    let policy = CompressionPolicy::builder()
        .fidelity(Fidelity::Lossless)
        .preview(true)
        .build()
        .unwrap();
    let run = |raw: &[u8], policy: &CompressionPolicy, start| {
        compress_local_in_session_with_shape(
            CompressionInput {
                format: InputFormat::AnthropicJson,
                bytes: raw.to_vec(),
            },
            policy,
            "/v1/compress",
            None,
            Some((AdapterFormat::AnthropicMessages, start)),
        )
    };
    for (raw, ambiguous) in [
        (br#"{ "system":"Keep the queue rules.", "messages":[{"role":"user","content":"Snapshot 2024-02-29."}] }"#.as_slice(), false),
        (br#"{ "system":"Snapshot 2024-02-30.", "messages":[{"role":"user","content":"Question"}] }"#, false),
        (br#"{ "system":"Snapshot 2024-02-29.", "\u0073ystem":"Shadowed system", "messages":[{"role":"user","content":"Question"}] }"#, true),
    ] {
        match run(raw, &policy, Instant::now()) {
            Ok(output) => {
                assert_eq!(output.bytes, raw);
                assert!(output.report.cache.is_none(), "unproved system-date report");
            }
            Err(TokenFoldError::InvalidInput(_)) if ambiguous => {}
            Err(error) => panic!("unexpected preview refusal: {error}"),
        }
    }

    let systems = [
        r#""Snapshot date 2024\u002d02-29; keep\/wire.""#,
        r#"[{ "type":"text", "text":"Snapshot date 2024-02-29; keep\/wire." }]"#,
    ];
    let prefix = format!(r#"{{ "model":"claude-sonnet-4-6", "system":{}"#, systems[0]);
    let raw = format!(r#"{prefix}, "messages":[{{"role":"user","content":"Question"}}] }}"#);
    let timed = CompressionPolicy::builder()
        .fidelity(Fidelity::Lossless)
        .preview(true)
        .deadline_ms(25)
        .build()
        .unwrap();
    let expired = run(
        raw.as_bytes(),
        &timed,
        Instant::now() - Duration::from_secs(1),
    )
    .unwrap();
    assert_eq!(expired.bytes, raw.as_bytes());
    assert!(expired.report.cache.is_none());
    assert_eq!(expired.report.bypass.unwrap().reason, "deadline");

    for system in systems {
        let prefix = format!(r#"{{ "model":"claude-sonnet-4-6", "system":{system}"#);
        let raw = format!(r#"{prefix}, "messages":[{{"role":"user","content":"Question"}}] }}"#);
        let output = run(raw.as_bytes(), &policy, Instant::now()).unwrap();
        assert_eq!(output.bytes, raw.as_bytes());
        let cache = output
            .report
            .cache
            .expect("missing structured system-date assessment");
        assert_eq!(cache.boundary_kind.as_deref(), Some("anthropic_system"));
        assert_eq!(cache.protected_bytes, prefix.len());
        assert!(cache.prefix_byte_identical);
        assert_eq!(cache.warnings.len(), 1);
        let evidence = serde_json::to_string(&cache).unwrap();
        assert!(!evidence.contains("2024-02-29") && !evidence.contains("Snapshot date 2024"));
    }
}

#[test]
fn openai_local_previews_report_date_drift_at_exact_raw_prefixes() {
    use std::time::{Duration, Instant};
    use tokenfold_adapters::observation::compress_local_in_session_with_shape;
    use tokenfold_core::{CompressionInput, Fidelity, InputFormat, TokenFoldError};

    let policy = |preview| {
        CompressionPolicy::builder()
            .fidelity(Fidelity::Lossless)
            .preview(preview)
            .build()
            .unwrap()
    };
    let preview = policy(true);
    let normal = policy(false);
    let timed = CompressionPolicy::builder()
        .fidelity(Fidelity::Lossless)
        .preview(true)
        .deadline_ms(25)
        .build()
        .unwrap();
    for (format, boundary, prefix, suffix, outside_prefix, ambiguous) in [
        (
            AdapterFormat::OpenAiChat,
            "openai_chat_system",
            r#"{ "model":"gpt-4o", "messages":[{"role":"system","content":"private canary 2024\u002d02-29\/"}, {"role":"system", "content":"Keep these rules."}"#,
            r#", {"role":"user","content":"Question"}] }"#,
            r#"{"messages":[{"role":"user","content":"Snapshot 2024-02-29"},{"role":"system","content":"Not a leading prefix, 2024-02-29"}]}"#,
            r#"{"messages":[{"role":"system","content":"Snapshot 2024-02-29","\u0063ontent":"shadowed"},{"role":"user","content":"Question"}]}"#,
        ),
        (
            AdapterFormat::OpenAiResponses,
            "openai_responses_instructions",
            r#"{ "model":"gpt-4o", "instructions":"private canary 2024\u002d02-29\/""#,
            r#", "input":[{"role":"user","content":"Question"}] }"#,
            r#"{"instructions":"Static rules.","input":[{"role":"user","content":"Snapshot 2024-02-29"}]}"#,
            r#"{"instructions":"Snapshot 2024-02-29","\u0069nstructions":"shadowed","input":[{"role":"user","content":"Question"}]}"#,
        ),
    ] {
        let run = |raw: &str, policy: &CompressionPolicy, start| {
            compress_local_in_session_with_shape(
                CompressionInput {
                    format: InputFormat::OpenAiJson,
                    bytes: raw.as_bytes().to_vec(),
                },
                policy,
                "/v1/compress",
                None,
                Some((format, start)),
            )
        };
        let raw = format!("{prefix}{suffix}");
        let output = run(&raw, &preview, Instant::now()).unwrap();
        assert_eq!(output.bytes, raw.as_bytes());
        let cache = output
            .report
            .cache
            .expect("missing structured system-date assessment");
        assert_eq!(cache.boundary_kind.as_deref(), Some(boundary));
        assert_eq!(cache.protected_bytes, prefix.len());
        assert!(cache.prefix_byte_identical);
        assert_eq!(cache.warnings.len(), 1);
        let evidence = serde_json::to_string(&cache).unwrap();
        assert!(!evidence.contains("private canary") && !evidence.contains("2024-02-29"));

        let oversized = format!(r#"{{"unused":"{}",{}"#, "x".repeat(64 * 1024), &raw[1..]);
        for (unchanged, policy, start) in [
            (outside_prefix, &preview, Instant::now()),
            (oversized.as_str(), &preview, Instant::now()),
            (raw.as_str(), &normal, Instant::now()),
            (
                raw.as_str(),
                &timed,
                Instant::now() - Duration::from_secs(1),
            ),
        ] {
            let output = run(unchanged, policy, start).unwrap();
            assert_eq!(output.bytes, unchanged.as_bytes());
            assert!(
                output.report.cache.is_none(),
                "{boundary}: diagnostic should abstain"
            );
        }
        match run(ambiguous, &preview, Instant::now()) {
            Ok(output) => assert!(output.report.cache.is_none()),
            Err(TokenFoldError::InvalidInput(_)) => {}
            Err(error) => panic!("unexpected preview refusal: {error}"),
        }
    }
}

#[test]
fn explicit_provider_preflight_time_counts_against_optional_compression() {
    use std::time::{Duration, Instant};
    use tokenfold_adapters::observation::compress_local_in_session_with_shape;
    use tokenfold_core::{CompressionInput, Fidelity, InputFormat};

    let fixture = serde_json::from_str::<Vec<Value>>(include_str!(
        "../../../tests/fixtures/sdk-prepare/requests.json"
    ))
    .unwrap()
    .remove(0);
    let original = fixture["call"]["request"].as_str().unwrap().as_bytes();
    let policy = CompressionPolicy::builder()
        .fidelity(Fidelity::Lossless)
        .deadline_ms(250)
        .build()
        .unwrap();
    let started = Instant::now() - Duration::from_secs(1);
    let output = compress_local_in_session_with_shape(
        CompressionInput {
            format: InputFormat::OpenAiJson,
            bytes: original.to_vec(),
        },
        &policy,
        "/v1/compress",
        None,
        Some((AdapterFormat::OpenAiChat, started)),
    )
    .unwrap();
    assert_eq!(output.bytes, original);
    assert_eq!(output.report.bypass.unwrap().reason, "deadline");
}

#[test]
fn explicit_lossless_local_provider_keeps_mandatory_masking_and_unsafe_number_bytes() {
    let fixtures: Vec<Value> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/sdk-prepare/requests.json"
    ))
    .unwrap();
    let canary = format!("ghp_{}", "Ab3".repeat(12));
    let raw = fixtures[0]["call"]["request"]
        .as_str()
        .unwrap()
        .replace("Keep  this", &canary)
        .replace("[ 1, 2, 3, 4, 5 ]", "[ 18446744073709551616 ]");
    let input = tokenfold_core::CompressionInput::openai_json(raw.as_bytes().to_vec());
    let policy = CompressionPolicy::builder()
        .fidelity(tokenfold_core::Fidelity::Lossless)
        .representation(Representation::Json)
        .build()
        .unwrap();
    let result = tokenfold_adapters::observation::compress_local(input, &policy, "cli").unwrap();
    let text = std::str::from_utf8(&result.bytes).unwrap();
    let (before, after) = raw.split_once(&canary).unwrap();
    assert!(text.starts_with(before) && text.ends_with(after));
    assert!(!text.contains(&canary));
    assert!(
        !serde_json::to_string(&result.report)
            .unwrap()
            .contains(&canary)
    );
    assert!(
        result
            .report
            .transforms
            .iter()
            .any(|stage| stage.id == "secret_redaction"
                && stage.status == tokenfold_core::report::TransformStatus::Applied)
    );
}

#[test]
fn native_prepare_request_validates_shape_and_admits_only_exact_required_budgets() {
    let body = FIXTURES[0]
        .render(
            "queue-1",
            "queue-1",
            &FIXTURES[0].wire(r#"{ "rows" : [ 1, 2, 3, 4, 5 ] }"#),
        )
        .replace("\"fixture\"", "\"gpt-4o-2024-08-06\"");
    let reply = native_request("openai_chat", &body, json!({}));
    let target = reply["tokens_after"].as_u64().unwrap();
    assert!(reply["saved"].as_u64().unwrap() > 0);
    assert_eq!(reply["exact"], true);
    assert_eq!(
        native_request(
            "openai_chat",
            &body,
            json!({"require_target":true,"target_tokens":target})
        )["budget_status"],
        "met"
    );
    for mode in ["passthrough", "observe"] {
        let refused = native_request(
            "openai_chat",
            &body,
            json!({"require_target":true,"target_tokens":target,"mode":mode}),
        );
        assert_eq!(refused["error"]["code"], "unmet");
        assert!(refused.get("output").is_none());
    }
    let anthropic = FIXTURES[1].render(
        "queue-1",
        "queue-1",
        &FIXTURES[1].wire(r#"{ "rows" : [ 1, 2, 3 ] }"#),
    );
    let estimate = native_request(
        "anthropic_messages",
        &anthropic,
        json!({"require_target":true,"target_tokens":10000}),
    );
    assert_eq!(estimate["error"]["code"], "unknown");
    assert!(estimate.get("output").is_none());
    assert_eq!(
        native_request("openai_chat", "{\"unknown\":1}", json!({}))["error"]["code"],
        "not_json"
    );
    assert_eq!(
        native_request("provider_guess", &body, json!({}))["error"]["code"],
        "bad_option"
    );
    assert_eq!(
        native_request("openai_chat", &body, json!({"format":"auto"}))["error"]["code"],
        "bad_option"
    );
    assert_eq!(
        native_request("openai_chat", &body, json!({"format":null}))["error"]["code"],
        "bad_option"
    );
}

#[test]
fn opaque_anthropic_tool_text_requires_a_linked_result_prefix() {
    let shape = json!({"model":"claude-sonnet-4-6", "messages":[
        {"role":"assistant","content":[
            {"type":"thinking","thinking":"private fixture","signature":"signed fixture"},
            {"type":"tool_use","id":"one","name":"lookup","input":{}},
            {"type":"tool_use","id":"two","name":"lookup","input":{}}
        ]},
        {"role":"user","content":[
            {"type":"tool_result","tool_use_id":"one","is_error":false,
             "content":[{"type":"text","text":null}]},
            {"type":"tool_result","tool_use_id":"two","content":"ordinary fixture"},
            {"type":"text","text":"following user text"}
        ]}
    ]});
    let call = |body: &Value, options: Value| {
        native_wire(&json!({
            "protocol":"anthropic_messages", "request":body.to_string(),
            "opaque_anthropic_part":[1,0,0], "options":options,
        }))
    };
    let admitted = call(&shape, json!({"policy":{"deadline_ms":0}}));
    assert_eq!(admitted["reason"], "not_json", "{admitted}");
    assert_eq!(admitted["changed"], false);
    assert_eq!(admitted["output"], "", "opaque shape must not be returned");
    assert_eq!(admitted["tokens_before"], Value::Null);
    assert_eq!(admitted["tokens_after"], Value::Null);
    assert_eq!(
        admitted["receipt"]["sdk_accounting"]["output"]["basis"],
        "unavailable"
    );
    assert!(admitted["receipt"]["units"].is_null() || admitted["receipt"]["units"] == json!([]));
    assert!(admitted["receipt"]["retrieval"].is_null());

    let hard = call(&shape, json!({"target_tokens":100,"require_target":true}));
    assert_eq!(hard["error"]["code"], "unknown", "{hard}");
    assert!(hard.get("output").is_none());
    let mixed = native_wire(&json!({
        "protocol":"anthropic_messages", "request":shape.to_string(),
        "opaque_anthropic_part":[1,0,0], "opaque_chat_part":[1,0],
    }));
    assert_eq!(mixed["error"]["code"], "bad_option", "{mixed}");

    for (path, invalid) in [
        ("/messages/0/content/2/id", json!("one")),
        ("/messages/1/content/1/tool_use_id", json!("one")),
        ("/messages/1/content/0/tool_use_id", json!("unlinked")),
        ("/messages/1/content/0/is_error", json!("false")),
        ("/messages/1/content/0/content/0/text", json!("not opaque")),
    ] {
        let mut body = shape.clone();
        *body.pointer_mut(path).unwrap() = invalid;
        let refused = call(&body, json!({}));
        assert_eq!(refused["error"]["code"], "not_json", "{path}: {refused}");
        assert!(refused.get("output").is_none());
    }
    let mut late = shape;
    late["messages"][1]["content"]
        .as_array_mut()
        .unwrap()
        .swap(1, 2);
    let refused = call(&late, json!({}));
    assert_eq!(refused["error"]["code"], "not_json", "{refused}");
    assert!(refused.get("output").is_none());
}

#[test]
fn opaque_tool_slots_are_unique_bounded_and_linked_to_one_result() {
    for (protocol, root, singular, path, field, kind, shape) in [
        (
            "openai_chat",
            vec![1],
            "opaque_chat_part",
            "/messages/1",
            "content",
            "text",
            json!({
                "messages":[
                    {"role":"assistant","tool_calls":[{"id":"one","function":{"name":"lookup"}}]},
                    {"role":"tool","tool_call_id":"one"}
                ]
            }),
        ),
        (
            "anthropic_messages",
            vec![1, 0],
            "opaque_anthropic_part",
            "/messages/1/content/0",
            "content",
            "text",
            json!({
                "messages":[
                    {"role":"assistant","content":[{"type":"tool_use","id":"one","name":"lookup","input":{}}]},
                    {"role":"user","content":[{"type":"tool_result","tool_use_id":"one"}]}
                ]
            }),
        ),
        (
            "openai_responses",
            vec![3],
            "opaque_responses_part",
            "/input/3",
            "output",
            "input_text",
            json!({
                "input":[
                    {"type":"function_call","call_id":"one","name":"lookup","arguments":"{}"},
                    {"type":"custom_tool_call","call_id":"two","name":"lookup","input":"grammar"},
                    {"type":"function_call_output","call_id":"one","output":"ordinary"},
                    {"type":"custom_tool_call_output","call_id":"two","status":"completed"}
                ]
            }),
        ),
    ] {
        let slot = |part| {
            let mut path: Vec<_> = root.iter().map(|&index| json!(index)).collect();
            path.push(part);
            Value::Array(path)
        };
        let request = |count| {
            let mut body = shape.clone();
            body.pointer_mut(path).unwrap()[field] =
                Value::Array(vec![json!({"type":kind,"text":null}); count]);
            body
        };
        let wire = |body: &Value, slots: Value, options| json!({"protocol":protocol,"request":body.to_string(),"opaque_tool_slots":slots,"options":options});
        let body = request(16);
        let slots = json!((0..16).map(|part| slot(json!(part))).collect::<Vec<_>>());
        let decision = native_wire(&wire(&body, slots.clone(), json!({})));
        assert_eq!(decision["reason"], "not_json", "{protocol}: {decision}");
        assert_eq!(decision["changed"], false);
        assert_eq!(decision["output"], "");
        assert_eq!(
            decision["receipt"]["sdk_accounting"]["output"],
            json!({"tokens":null,"basis":"unavailable"})
        );
        assert!(decision["receipt"]["retrieval"].is_null());
        let hard = native_wire(&wire(
            &body,
            slots,
            json!({"target_tokens":100,"require_target":true}),
        ));
        assert_eq!(hard["error"]["code"], "unknown", "{protocol}: {hard}");
        assert!(hard.get("output").is_none());

        let mut string = body.clone();
        string.pointer_mut(path).unwrap()[field][1]["text"] = json!("ordinary");
        let mut both = wire(&body, json!([slot(json!(0)), slot(json!(1))]), json!({}));
        both[singular] = slot(json!(0));
        let mut mixed_null = both.clone();
        mixed_null[singular] = Value::Null;
        for invalid in [
            both,
            mixed_null,
            wire(&body, Value::Null, json!({})),
            wire(&body, json!([]), json!({})),
            wire(&body, json!([slot(json!(0)), slot(json!(0))]), json!({})),
            wire(&body, json!([slot(Value::Null), slot(json!(1))]), json!({})),
            wire(&body, json!([slot(json!(0)), slot(json!(16))]), json!({})),
            wire(&string, json!([slot(json!(0)), slot(json!(1))]), json!({})),
            wire(
                &request(17),
                json!((0..17).map(|part| slot(json!(part))).collect::<Vec<_>>()),
                json!({}),
            ),
        ] {
            let refused = native_wire(&invalid);
            assert!(refused["error"].is_object(), "{protocol}: {refused}");
            assert!(refused.get("output").is_none());
        }
    }

    let two_results = json!({"messages":[
        {"role":"assistant","tool_calls":[{"id":"one"},{"id":"two"}]},
        {"role":"tool","tool_call_id":"one","content":[{"type":"text","text":null}]},
        {"role":"tool","tool_call_id":"unlinked","content":[{"type":"text","text":null}]}
    ]});
    let refused = native_wire(&json!({
        "protocol":"openai_chat","request":two_results.to_string(),"opaque_tool_slots":[[1,0],[2,0]]
    }));
    assert!(refused["error"].is_object(), "{refused}");
    assert!(refused.get("output").is_none());
}

#[test]
fn opaque_tool_slots_verify_all_claimed_result_groups() {
    let parts = |kind, count| Value::Array(vec![json!({"type":kind,"text":null}); count]);
    for (protocol, first, second, third, broken_id, shape) in [
        (
            "openai_chat",
            vec![1],
            vec![2],
            vec![4],
            "/messages/4/tool_call_id",
            json!({
                "messages":[
                    {"role":"assistant","tool_calls":[{"id":"one"},{"id":"two"}]},
                    {"role":"tool","tool_call_id":"one","content":null},
                    {"role":"tool","tool_call_id":"two","content":parts("text",7)},
                    {"role":"assistant","tool_calls":[{"id":"three"}]},
                    {"role":"tool","tool_call_id":"three","content":parts("text",8)}
                ]
            }),
        ),
        (
            "anthropic_messages",
            vec![1, 0],
            vec![1, 1],
            vec![3, 0],
            "/messages/3/content/0/tool_use_id",
            json!({
                "messages":[
                    {"role":"assistant","content":[{"type":"tool_use","id":"one"},{"type":"tool_use","id":"two"}]},
                    {"role":"user","content":[
                        {"type":"tool_result","tool_use_id":"one","content":null},
                        {"type":"tool_result","tool_use_id":"two","content":parts("text",7)}
                    ]},
                    {"role":"assistant","content":[{"type":"tool_use","id":"three"}]},
                    {"role":"user","content":[{"type":"tool_result","tool_use_id":"three","content":parts("text",8)}]}
                ]
            }),
        ),
        (
            "openai_responses",
            vec![2],
            vec![3],
            vec![5],
            "/input/5/call_id",
            json!({
                "previous_response_id":"history","input":[
                    {"type":"function_call","call_id":"one"},
                    {"type":"custom_tool_call","call_id":"two","input":"grammar"},
                    {"type":"function_call_output","call_id":"one","output":null},
                    {"type":"custom_tool_call_output","call_id":"two","output":parts("input_text",7)},
                    {"type":"function_call","call_id":"three"},
                    {"type":"function_call_output","call_id":"three","output":parts("input_text",8)}
                ]
            }),
        ),
    ] {
        let slot = |root: &[usize], part| {
            let mut path: Vec<_> = root.iter().map(|&index| json!(index)).collect();
            path.push(part);
            Value::Array(path)
        };
        // Mix the wire order to make the proof independent of which result was claimed first.
        let mut slots: Vec<_> = (0..8).map(|part| slot(&third, json!(part))).collect();
        slots.push(slot(&first, Value::Null));
        slots.extend((0..7).map(|part| slot(&second, json!(part))));
        let call = |body: &Value, options| {
            native_wire(&json!({
                "protocol":protocol,"request":body.to_string(),"opaque_tool_slots":slots,"options":options
            }))
        };
        let admitted = call(&shape, json!({}));
        assert_eq!(admitted["reason"], "not_json", "{protocol}: {admitted}");
        assert_eq!(admitted["output"], "");
        assert_eq!(
            admitted["receipt"]["sdk_accounting"]["output"],
            json!({"tokens":null,"basis":"unavailable"})
        );
        assert!(admitted["receipt"]["retrieval"].is_null());
        let hard = call(&shape, json!({"target_tokens":100,"require_target":true}));
        assert_eq!(hard["error"]["code"], "unknown", "{protocol}: {hard}");
        assert!(hard.get("output").is_none());

        let mut invalid = shape;
        *invalid.pointer_mut(broken_id).unwrap() = json!("unlinked");
        let refused = call(&invalid, json!({}));
        assert_eq!(
            refused["error"]["code"], "not_json",
            "{protocol}: {refused}"
        );
        assert!(refused.get("output").is_none());
    }
}

#[test]
fn opaque_scalar_tool_text_requires_a_present_null_slot() {
    let responses = json!({"model":"gpt-4o","previous_response_id":"history","input":[
        {"type":"function_call","call_id":"one","name":"lookup","arguments":"{}"},
        {"type":"custom_tool_call","call_id":"two","name":"lookup","input":"grammar"},
        {"type":"function_call_output","call_id":"one","status":"completed","output":"ordinary"},
        {"type":"custom_tool_call_output","call_id":"two","status":"completed","output":"ordinary"}
    ]});
    for (protocol, marker, slot, result, field, mut shape) in [
        (
            "openai_chat",
            "opaque_chat_part",
            json!([1, null]),
            "/messages/1",
            "content",
            json!({
                "model":"gpt-4o","messages":[
                    {"role":"assistant","tool_calls":[{"id":"one","type":"function",
                        "function":{"name":"lookup","arguments":"{}"}}]},
                    {"role":"tool","tool_call_id":"one","content":null}
                ]
            }),
        ),
        (
            "anthropic_messages",
            "opaque_anthropic_part",
            json!([1, 0, null]),
            "/messages/1/content/0",
            "content",
            json!({
                "model":"claude-sonnet-4-6","messages":[
                    {"role":"assistant","content":[{"type":"tool_use","id":"one","name":"lookup","input":{}}]},
                    {"role":"user","content":[{"type":"tool_result","tool_use_id":"one","content":null}]}
                ]
            }),
        ),
        (
            "openai_responses",
            "opaque_responses_part",
            json!([2, null]),
            "/input/2",
            "output",
            responses.clone(),
        ),
        (
            "openai_responses",
            "opaque_responses_part",
            json!([3, null]),
            "/input/3",
            "output",
            responses,
        ),
    ] {
        shape.pointer_mut(result).unwrap()[field] = Value::Null;
        let call = |body: &Value, options: Value| {
            let mut wire =
                json!({"protocol":protocol,"request":body.to_string(),"options":options});
            wire[marker] = slot.clone();
            native_wire(&wire)
        };
        let decision = call(&shape, json!({}));
        assert_eq!(
            decision["reason"], "not_json",
            "{protocol} {slot}: {decision}"
        );
        assert_eq!(decision["changed"], false);
        assert_eq!(decision["output"], "");
        assert_eq!(
            decision["receipt"]["sdk_accounting"]["output"],
            json!({"tokens":null,"basis":"unavailable"})
        );
        assert!(decision["receipt"]["retrieval"].is_null());
        let hard = call(&shape, json!({"target_tokens":100,"require_target":true}));
        assert_eq!(
            hard["error"]["code"], "unknown",
            "{protocol} {slot}: {hard}"
        );
        assert!(hard.get("output").is_none());

        let normal = native_request(
            protocol,
            &shape.to_string(),
            json!({"policy":{"deadline_ms":0}}),
        );
        assert_ne!(
            normal["reason"], "not_json",
            "legitimate JSON null is not an opaque claim"
        );
        assert_eq!(normal["output"], shape.to_string());
        for invalid in [Some(json!("ordinary string")), Some(json!([])), None] {
            let mut body = shape.clone();
            let target = body.pointer_mut(result).unwrap().as_object_mut().unwrap();
            if let Some(invalid) = invalid {
                target.insert(field.into(), invalid);
            } else {
                target.remove(field);
            }
            let refused = call(&body, json!({}));
            assert_eq!(
                refused["error"]["code"], "not_json",
                "{protocol} {slot}: {refused}"
            );
            assert!(refused.get("output").is_none());
        }
    }
}

#[test]
fn opaque_responses_tool_text_requires_a_complete_local_call_batch() {
    let shape = json!({"model":"gpt-4o", "input":[
        {"type":"reasoning","encrypted_content":"opaque fixture"},
        {"type":"function_call","call_id":"one","name":"lookup","arguments":"{}"},
        {"type":"custom_tool_call","call_id":"two","name":"lookup","input":"opaque grammar"},
        {"type":"function_call_output","call_id":"one","status":"completed",
         "output":[{"type":"input_text","text":"ordinary fixture"}]},
        {"type":"custom_tool_call_output","call_id":"two","status":"completed",
         "output":[{"type":"input_text","text":"ordinary fixture"}]}
    ]});
    let call = |body: &Value, index: usize, options: Value| {
        native_wire(&json!({
            "protocol":"openai_responses", "request":body.to_string(),
            "opaque_responses_part":[index,0], "options":options,
        }))
    };
    for index in [3, 4] {
        let mut body = shape.clone();
        body["input"][index]["output"][0]["text"] = Value::Null;
        let admitted = call(&body, index, json!({"policy":{"deadline_ms":0}}));
        assert_eq!(admitted["reason"], "not_json", "{index}: {admitted}");
        assert_eq!(admitted["changed"], false);
        assert_eq!(admitted["output"], "", "opaque shape must not be returned");
        assert_eq!(admitted["tokens_before"], Value::Null);
        assert_eq!(admitted["tokens_after"], Value::Null);
        assert_eq!(
            admitted["receipt"]["sdk_accounting"]["output"]["basis"],
            "unavailable"
        );
        assert!(admitted["receipt"]["retrieval"].is_null());

        let hard = call(
            &body,
            index,
            json!({"target_tokens":100,"require_target":true}),
        );
        assert_eq!(hard["error"]["code"], "unknown", "{hard}");
        assert!(hard.get("output").is_none());
    }

    let mut shape = shape;
    shape["input"][3]["output"][0]["text"] = Value::Null;
    let refuse = |body: &Value, index| {
        let refused = call(body, index, json!({}));
        assert_eq!(refused["error"]["code"], "not_json", "{body}: {refused}");
        assert!(refused.get("output").is_none());
    };
    for (path, invalid) in [
        ("/input/2/call_id", json!("one")),
        ("/input/4/call_id", json!("one")),
        ("/input/2/input", json!(false)),
        ("/input/3/type", json!("custom_tool_call_output")),
        ("/input/3/status", json!("in_progress")),
        ("/input/4/status", json!("in_progress")),
        ("/input/3/output/0/type", json!("input_file")),
        ("/input/3/output/0/text", json!("not opaque")),
    ] {
        let mut body = shape.clone();
        *body.pointer_mut(path).unwrap() = invalid;
        refuse(&body, 3);
    }
    let mut split = shape.clone();
    split["input"].as_array_mut().unwrap().insert(
        4,
        json!({"type":"message","role":"user","content":"split the result batch"}),
    );
    refuse(&split, 3);
    let continuation = json!({"previous_response_id":"remote-only",
                              "input":[shape["input"][3].clone()]});
    refuse(&continuation, 0);

    let mut separate_calls = shape.clone();
    separate_calls["input"].as_array_mut().unwrap().insert(
        2,
        json!({"type":"reasoning","encrypted_content":"opaque separator"}),
    );
    assert_eq!(call(&separate_calls, 4, json!({}))["reason"], "not_json");

    let mut repeated = shape;
    repeated["input"].as_array_mut().unwrap().extend([
        json!({"type":"message","role":"user","content":"new group"}),
        json!({"type":"function_call_output","call_id":"one","output":"duplicate result"}),
    ]);
    refuse(&repeated, 3);
}

#[test]
fn timed_native_provider_retains_the_baseline_when_its_count_is_unavailable() {
    let body = FIXTURES[0]
        .render(
            "queue-1",
            "queue-1",
            &FIXTURES[0].wire(&format!(r#"{{ "row" : "{}" }}"#, "x".repeat(2048))),
        )
        .replace("\"fixture\"", "\"gpt-4o-2024-08-06\"");
    for mode in ["optimize", "observe"] {
        let options = json!({"mode":mode,"policy":{"deadline_ms":5000},"target_tokens":10000});
        let decision = native_request("openai_chat", &body, options.clone());
        assert_eq!(decision["output"], body);
        assert_eq!(decision["reason"], "count_unavailable");
        assert_eq!(decision["changed"], false);
        assert_eq!(decision["exact"], false);
        assert_eq!(decision["budget_status"], "unknown");
        for key in ["tokens_before", "tokens_after", "saved", "would_save"] {
            assert!(decision[key].is_null(), "{key} must not look measured");
        }
        assert!(decision["receipt"]["sdk_accounting"]["original"]["tokens"].is_null());
        assert!(decision["receipt"]["units"].is_null());
        let mut required = options;
        required["require_target"] = json!(true);
        let refusal = native_request("openai_chat", &body, required);
        assert_eq!(refusal["error"]["code"], "unknown");
        assert!(refusal.get("output").is_none());
    }
    let invalid = native_request(
        "openai_chat",
        r#"{"messages":["#,
        json!({"policy":{"deadline_ms":5000}}),
    );
    assert_eq!(invalid["error"]["code"], "not_json");
    let wire = json!({"protocol":"openai_chat","request":body,
        "options":{"policy":{"deadline_ms":5000},"target_tokens":512,"require_target":true}});
    let mut host = tokenfold_adapters::sdk::begin_prepare(&wire.to_string(), "host", true).unwrap();
    let action: Value = serde_json::from_str(&host.action().unwrap()).unwrap();
    assert_eq!(action["purpose"], "original");
    assert_eq!(action["payload"], body);
    let done: Value = serde_json::from_str(
        &host
            .step(r#"{"candidate_id":1,"counter_id":"host","tokens":512,"basis":"exact"}"#)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(done["action"], "done");
    let baseline: Value = serde_json::from_str(&host.finish().unwrap()).unwrap();
    assert_eq!(baseline["output"], body);
    assert_eq!(baseline["budget_status"], "met");
    assert_eq!(baseline["tokens_after"], 512);
    assert_eq!(baseline["receipt"]["sdk_accounting"]["counter_id"], "host");
}

#[test]
fn native_prepare_request_keeps_secret_bearing_units_inline() {
    let secret = "sk-TESTONLY0123456789abcdefghijkl";
    let content = format!(r#"{{ "secret": "{secret}", "rows": [1, 2, 3] }}"#);
    let fixture = &FIXTURES[0];
    let body = fixture.render("queue-1", "queue-1", &fixture.wire(&content));
    let reply = native_request("openai_chat", &body, json!({}));
    assert_eq!(reply["output"], body);
    assert_eq!(reply["changed"], false);
    assert!(!reply["receipt"].to_string().contains(secret));

    let expired = native_request(
        "openai_chat",
        r#"{"messages":[]}"#,
        json!({"mode":"observe","policy":{"deadline_ms":0}}),
    );
    assert_eq!(expired["output"], r#"{"messages":[]}"#);
    assert_eq!(expired["reason"], "deadline");
    assert!(expired["would_save"].is_null());
}

#[test]
fn native_gemini_projects_and_minifies_only_the_newest_unsigned_response() {
    let older = r#"{ "old" : [ 1, 2, 3 ] }"#;
    let newest = r#"{ "rows" : [ 1, 2, 3, 4, 5, 6, 7 ], "lexeme": "\u0061\/" }"#;
    let older_pair = r#"{"role":"model","parts":[{"functionCall":{"name":"queue","id":"prior"},"thoughtSignature":"older\/\u0061"}]},
        {"role":"user","parts":[{"functionResponse":{"name":"queue","id":"prior","response":OLDER}}]},"#
        .replace("OLDER", older);
    let fixture = &FIXTURES[3];
    let body = fixture.render("next", "next", newest).replacen(
        r#"{"role":"model","parts":"#,
        &format!(r#"{older_pair}{{"role":"model","parts":"#),
        1,
    );
    let expected = body.replace(newest, r#"{"rows":[1,2,3,4,5,6,7],"lexeme":"\u0061\/"}"#);
    let options = json!({"policy":{"compress_system":true,"compress_user_messages":true}});
    let optimized = native_request("gemini_generate", &body, options.clone());
    assert_eq!(optimized["output"], expected);
    assert_eq!(optimized["changed"], true);
    assert_eq!(optimized["fidelity"], "lossless");
    assert_eq!(optimized["exact"], false);
    assert_eq!(optimized["receipt"]["output_encoding"], "json");
    assert_eq!(
        optimized["receipt"]["units"][0]["path"],
        "/contents/4/parts/0/functionResponse/response"
    );
    assert_eq!(
        optimized["receipt"]["units"][0]["lossless_proof"],
        "json_whitespace_only"
    );
    assert_eq!(optimized["receipt"]["units"].as_array().unwrap().len(), 1);
    assert_eq!(optimized["receipt"]["retrieval"], Value::Null);

    let mut observe = options.clone();
    observe["mode"] = "observe".into();
    let observed = native_request("gemini_generate", &body, observe);
    assert_eq!(observed["output"], body);
    assert_eq!(observed["changed"], false);
    assert_eq!(observed["mode"], "observe");
    assert_eq!(observed["receipt"]["mode"], "observe");
    assert_eq!(observed["receipt"]["output_encoding"], "json");
    assert_eq!(observed["would_save"], optimized["saved"]);
    assert!(observed["would_save"].as_u64().unwrap() > 0);
    let pass = native_request("gemini_generate", &body, json!({"mode":"passthrough"}));
    assert_eq!(pass["output"], body);
    assert_eq!(pass["receipt"]["mode"], "passthrough");
    assert!(pass["would_save"].is_null());

    let canonical = serde_json::to_string(&serde_json::from_str::<Value>(&body).unwrap()).unwrap();
    let decoded = native_request("gemini_generate", &canonical, options);
    assert_eq!(decoded["output"], canonical);
    assert_eq!(decoded["changed"], false);
    assert_eq!(
        serde_json::from_str::<Value>(&expected).unwrap(),
        serde_json::from_str::<Value>(&canonical).unwrap()
    );
}

#[test]
fn native_gemini_refuses_unsafe_options_and_keeps_ambiguous_or_protected_results_inline() {
    let unit = r#"{ "rows" : [ 1, 2, 3, 4, 5 ], "status": "ready" }"#;
    let body = FIXTURES[3].render("next", "next", unit);
    let mismatch = FIXTURES[3].render("next", "other", unit);
    let protected = body.replace(
        r#"{"functionResponse":{"#,
        r#"{"thoughtSignature":"keep\/\u0061","functionResponse":{"#,
    );
    let mixed_fields = body.replace(
        r#"{"functionResponse":{"#,
        r#"{"text":"also text","functionResponse":{"#,
    );
    let mixed_alias = body.replace(
        r#"{"text":"Keep  this"}"#,
        r#"{"function_response":{"id":"other","name":"queue","response":{"x":1}}}"#,
    );
    let secret = body.replace(r#""ready""#, r#""sk-TESTONLY0123456789abcdefghijkl""#);
    for wire in [mismatch, protected, mixed_fields, mixed_alias, secret] {
        let reply = native_request("gemini_generate", &wire, json!({}));
        assert_eq!(reply["output"], wire);
        assert_eq!(reply["changed"], false);
    }
    let duplicate = body.replace(
        r#""status": "ready""#,
        r#""status": "ready", "status": "other""#,
    );
    let refused = native_request("gemini_generate", &duplicate, json!({}));
    assert_eq!(refused["error"]["code"], "not_json");
    assert!(refused.get("output").is_none());
    for options in [
        json!({"representation":"folded"}),
        json!({"fidelity":"lossy","allow_unrecoverable":true}),
    ] {
        let refused = native_request("gemini_generate", &body, options);
        assert_eq!(refused["error"]["code"], "bad_option");
        assert!(refused.get("output").is_none());
    }
    let hard = native_request(
        "gemini_generate",
        &body,
        json!({"target_tokens":1024,"require_target":true}),
    );
    assert_eq!(hard["error"]["code"], "unknown");
    assert!(hard.get("output").is_none());
}

#[test]
fn native_gemini_rejects_non_boolean_thought_fields_in_the_latest_exchange() {
    let unit = r#"{ "rows" : [ 1, 2, 3, 4, 5, 6, 7 ] }"#;
    let body = FIXTURES[3].render("next", "next", unit);
    for prefix in [
        r#"{"functionResponse":"#,
        r#"{"functionCall":"#,
        r#"{"text":"Keep  this""#,
    ] {
        let with_flag = |flag| {
            body.replacen(
                prefix,
                &format!(r#"{{"thought":{flag},{}"#, &prefix[1..]),
                1,
            )
        };
        let ordinary = with_flag("false");
        assert_ne!(ordinary, body);
        assert_eq!(
            native_request("gemini_generate", &ordinary, json!({}))["changed"],
            true
        );
        for non_boolean in ["null", r#""opaque""#, "0"] {
            let malformed = with_flag(non_boolean);
            let reply = native_request("gemini_generate", &malformed, json!({}));
            assert_eq!(reply["output"], malformed, "{prefix}, {non_boolean}");
            assert_eq!(reply["changed"], false);
        }
    }

    // Do not widen the existing proxy-format policy while tightening the SDK.
    let proxy_baseline = body.replacen(
        r#"{"functionResponse":"#,
        r#"{"thought":null,"functionResponse":"#,
        1,
    );
    let direct = compress_observations_with_receipts(
        AdapterFormat::GeminiGenerateContent,
        proxy_baseline.as_bytes(),
        &enabled(),
        &lossless(),
        None,
    )
    .unwrap();
    assert_eq!(direct.outcome.disposition, Disposition::Compressed);
    assert_eq!(
        direct.outcome.bytes,
        proxy_baseline
            .replace(unit, r#"{"rows":[1,2,3,4,5,6,7]}"#)
            .as_bytes()
    );
}

#[test]
fn native_gemini_does_not_partially_minify_an_unproved_parallel_exchange() {
    let body = r#"{"contents":[
      {"role":"model","parts":[
        {"functionCall":{"name":"queue","id":"one"},"thoughtSignature":"opaque\/signed"},
        {"functionCall":{"name":"queue","id":"two"}}]},
      {"role":"user","parts":[
        {"functionResponse":{"name":"queue","id":"one","response":{ "rows": [ 1, 2, 3, 4, 5, 6, 7 ] }}},
        {"functionResponse":{"name":"queue","id":"two","response":{ "unsafe": 18446744073709551616 }}}]}]}"#;
    let reply = native_request("gemini_generate", body, json!({}));
    assert_eq!(reply["output"], body);
    assert_eq!(reply["changed"], false);
    assert_eq!(reply["reason"], "unsafe_number");
}

#[test]
fn gemini_reserve_uses_the_named_route_model_without_changing_the_wire() {
    let fixture = &FIXTURES[3];
    let body = fixture.render("queue-1", "queue-1", r#"{ "rows" : [ 1, 2, 3 ] }"#);
    let expected = fixture.render("queue-1", "queue-1", r#"{"rows":[1,2,3]}"#);
    let model = "gemini-3.8-flash";
    let builder = || CompressionPolicy::builder().representation(Representation::Json);
    let within = builder()
        .reserve_output_tokens(65_536)
        .target_tokens(configured_estimator().count_bytes(expected.as_bytes()))
        .build()
        .unwrap();
    let report = compress_gemini_observations_with_receipts(
        model,
        body.as_bytes(),
        &enabled(),
        &within,
        None,
    )
    .unwrap();
    assert_eq!(report.outcome.disposition, Disposition::Compressed);
    assert_eq!(report.outcome.bytes, expected.as_bytes());
    assert_eq!(report.units[0].route, fixture.route);

    let no_input = builder()
        .reserve_output_tokens(65_536)
        .target_tokens(0)
        .build()
        .unwrap();
    let report = compress_gemini_observations_with_receipts(
        model,
        body.as_bytes(),
        &enabled(),
        &no_input,
        None,
    )
    .unwrap();
    assert_eq!(report.outcome.bytes, body.as_bytes());
    assert_eq!(
        report.outcome.disposition,
        Disposition::KeptBaseline {
            reason: "input target is zero".into(),
        }
    );

    // A hard target cannot be verified by the approximate Gemini token count.
    let hard = builder()
        .reserve_output_tokens(65_536)
        .target_tokens(configured_estimator().count_bytes(expected.as_bytes()))
        .require_target(true)
        .build()
        .unwrap();
    let unverified =
        compress_gemini_observations_with_receipts(model, body.as_bytes(), &enabled(), &hard, None)
            .unwrap();
    assert_eq!(unverified.outcome.bytes, body.as_bytes());
    assert!(unverified.units.is_empty());

    let over = builder().reserve_output_tokens(65_537).build().unwrap();
    let report =
        compress_gemini_observations_with_receipts(model, body.as_bytes(), &enabled(), &over, None)
            .unwrap();
    assert_eq!(report.outcome.bytes, body.as_bytes());
    assert_eq!(
        report.outcome.disposition,
        Disposition::KeptBaseline {
            reason: "output reserve exceeds model output limit".into(),
        }
    );

    let spoofed = body.replacen('{', r#"{"model":"gemini-3.8-flash","#, 1);
    let expected = expected.replacen('{', r#"{"model":"gemini-3.8-flash","#, 1);
    for name in ["unknown", "gpt-4o"] {
        let report = compress_gemini_observations_with_receipts(
            name,
            spoofed.as_bytes(),
            &enabled(),
            &over,
            None,
        )
        .unwrap();
        assert_eq!(report.outcome.disposition, Disposition::Compressed);
        assert_eq!(report.outcome.bytes, expected.as_bytes());
    }
}

impl Fixture {
    fn wire(&self, text: &str) -> String {
        if self.object {
            text.into()
        } else {
            serde_json::to_string(text).unwrap()
        }
    }

    fn render(&self, call: &str, result: &str, unit: &str) -> String {
        self.template
            .replace("CALL_ID", call)
            .replace("RESULT_ID", result)
            .replace("UNIT", unit)
    }
}

#[test]
fn golden_and_seeded_provider_requests_change_only_the_receipted_unit_span() {
    let policy = lossless();
    for fixture in FIXTURES {
        // The first iteration is the fixed golden; the rest vary syntax, identifiers,
        // progress numbers and whitespace while preserving independent expected wire bytes.
        let mut state = 0u64;
        for case in 0..32 {
            let ws = [" ", "\t", "\r\n    ", "          "][(state & 3) as usize];
            let id = format!("call_{state:016x}");
            let wire_id = if case % 2 == 0 {
                id.clone()
            } else {
                format!(r"\u0063all_{state:016x}")
            };
            let before = fixture.wire(&format!(
                r#"{{{ws}"rows":{ws}[1,{ws}{state}, {ws}3],{ws}"amount": {ws}1.000000000000000001, "detail":{ws}"\u0061\/b  雪"{ws}}}"#
            ));
            let after = fixture.wire(&format!(
                r#"{{"rows":[1,{state},3],"amount":1.000000000000000001,"detail":"\u0061\/b  雪"}}"#
            ));
            let body = fixture.render(&wire_id, &id, &before);
            let expected = fixture.render(&wire_id, &id, &after);
            let report = compress_observations_with_receipts(
                fixture.format,
                body.as_bytes(),
                &enabled(),
                &policy,
                None,
            )
            .unwrap();
            let context = format!("{:?} case {case}, seed {state}", fixture.format);
            assert_eq!(
                report.outcome.disposition,
                Disposition::Compressed,
                "{context}"
            );
            assert_eq!(report.outcome.bytes, expected.as_bytes(), "{context}");
            let fallback = configured_estimator();
            assert!(
                fallback.count_bytes(&report.outcome.bytes)
                    <= fallback.count_bytes(body.as_bytes()),
                "{context}: assembled token count grew"
            );
            assert!(
                serde_json::from_slice::<Value>(&report.outcome.bytes).is_ok(),
                "{context}"
            );
            assert_eq!(report.outcome.compressed_results, 1, "{context}");
            assert_eq!(report.outcome.original_bytes, body.len(), "{context}");
            assert_eq!(report.outcome.compressed_bytes, expected.len(), "{context}");
            assert_eq!(report.reverted_units, 0, "{context}");
            let [unit] = report.units.as_slice() else {
                panic!("{context}: expected a single unit receipt");
            };
            assert_eq!(unit.path, fixture.unit_path, "{context}");
            assert_eq!(unit.route, fixture.route, "{context}");
            assert_eq!(unit.role, "tool", "{context}");
            assert_eq!(
                unit.lossless_proof.as_deref(),
                Some("json_whitespace_only"),
                "{context}"
            );
            assert_eq!(
                unit.sha256_before,
                hex_sha256(before.as_bytes()),
                "{context}"
            );
            assert_eq!(unit.sha256_after, hex_sha256(after.as_bytes()), "{context}");
            assert!(unit.tokens_after < unit.tokens_before, "{context}");
            assert!(unit.skip_reason.is_none(), "{context}");

            // Broken linkage must not be repaired by the adapter, and a truncated
            // prefix must not be rewritten into a plausible-looking request.
            let unlinked = fixture.render(&wire_id, "not_the_call", &before);
            let call_key = if fixture.format == AdapterFormat::OpenAiResponses {
                "call_id"
            } else {
                "id"
            };
            let call = format!(r#""{call_key}":"{wire_id}""#);
            assert!(body.contains(&call), "{context}: fixture missing call ID");
            let duplicate = body.replacen(&call, &format!(r#""{call_key}":"shadowed",{call}"#), 1);
            let prefix = &body.as_bytes()[..(state as usize % body.len())];
            for rejected in [unlinked.as_bytes(), duplicate.as_bytes(), prefix] {
                let report = compress_observations_with_receipts(
                    fixture.format,
                    rejected,
                    &enabled(),
                    &policy,
                    None,
                )
                .unwrap();
                assert!(!report.outcome.disposition.is_compressed(), "{context}");
                assert_eq!(report.outcome.bytes, rejected, "{context}");
                assert!(report.units.is_empty(), "{context}");
            }
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        }
    }
}

#[test]
fn chat_does_not_rewrite_orphaned_or_ambiguous_tool_results() {
    let content = r#"{ "rows": [ "a", "b", "c" ],  "state": "pending" }"#;
    let call = |id: Value| {
        json!({
            "id":id, "type":"function", "function":{"name":"queue","arguments":"{}"}
        })
    };
    let result = |id: Value| json!({"role":"tool","tool_call_id":id,"content":content});
    for (label, messages) in [
        ("no assistant", vec![result(json!("call_a"))]),
        (
            "no tool calls",
            vec![
                json!({"role":"assistant","content":"text only"}),
                result(json!("call_a")),
            ],
        ),
        (
            "missing call id in a parallel group",
            vec![
                json!({"role":"assistant","tool_calls":[call(json!("call_a")), call(Value::Null)]}),
                result(json!("call_a")),
            ],
        ),
        (
            "empty call and response id",
            vec![
                json!({"role":"assistant","tool_calls":[call(json!(""))]}),
                result(json!("")),
            ],
        ),
        (
            "matching plus unidentified result",
            vec![
                json!({"role":"assistant","tool_calls":[call(json!("call_a"))]}),
                result(json!("call_a")),
                result(Value::Null),
            ],
        ),
        (
            "duplicate parallel id",
            vec![
                json!({"role":"assistant","tool_calls":[call(json!("call_a")), call(json!("call_a"))]}),
                result(json!("call_a")),
                result(json!("call_a")),
            ],
        ),
    ] {
        let body = serde_json::to_vec(&json!({"model":"fixture","messages":messages})).unwrap();
        let report = compress_observations_with_receipts(
            AdapterFormat::OpenAiChat,
            &body,
            &enabled(),
            &lossless(),
            None,
        )
        .unwrap();
        assert_eq!(
            report.outcome.disposition,
            Disposition::NoEligibleResult,
            "{label}"
        );
        assert_eq!(report.outcome.bytes, body, "{label}");
        assert!(report.units.is_empty(), "{label}");
    }
}

#[test]
fn reversible_prose_ranker_receives_original_groups_and_falls_back_when_unavailable() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use tokenfold_core::{
        Fidelity,
        budget::{ProseScorer, PruningPolicy},
    };
    struct Busy(AtomicBool);
    impl ProseScorer for Busy {
        fn scores(&self, query: &str, groups: &[String]) -> Option<Vec<f64>> {
            assert_eq!(query, "retry delay");
            assert!(groups.iter().any(|s| s.contains("seven seconds")));
            self.0.store(true, Ordering::Relaxed);
            None
        }
    }
    let filler = "The staff reviewed all of the equipment in the port before departure ".repeat(48);
    let text = format!(
        "Start.\nRetry delay is seven seconds.\n{filler}.\nPause before trying again.\nEnd."
    );
    let policy = CompressionPolicy::builder()
        .fidelity(Fidelity::Reversible)
        .representation(Representation::Json)
        .pruning(PruningPolicy {
            keep_ratio: Some(0.5),
            preserve_paths: Vec::new(),
            retrieval_store: None,
            retrieval_namespace: None,
        })
        .build()
        .unwrap();
    for fixture in &FIXTURES[..3] {
        let wire = fixture
            .render("queue-1", "queue-1", &fixture.wire(&text))
            .replace("Check the queue.", "retry delay")
            .replace("Keep  this", "retry delay");
        let plan = |policy| {
            tokenfold_adapters::observation::plan_reversible_forwarding(
                fixture.format,
                wire.as_bytes(),
                policy,
                std::time::Instant::now(),
            )
            .unwrap_or_else(|_| panic!("invalid plan"))
        };
        let busy = Arc::new(Busy(AtomicBool::new(false)));
        let ranked = policy.clone().with_prose_scorer(busy.clone());
        let fallback = plan(&ranked);
        assert!(
            busy.0.load(Ordering::Relaxed),
            "{:?} {:?}",
            fixture.format,
            fallback.reason
        );
        assert!(!fallback.originals.is_empty());
        assert_eq!(fallback.candidate, plan(&policy).candidate);
    }
}
