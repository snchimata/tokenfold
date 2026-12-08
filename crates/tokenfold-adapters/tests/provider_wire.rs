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

fn native_request(protocol: &str, request: &str, options: Value) -> Value {
    let wire = json!({"protocol":protocol,"request":request,"options":options});
    serde_json::from_str(&tokenfold_adapters::sdk::prepare_request_json(&wire.to_string()).unwrap())
        .unwrap()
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
fn native_prepare_request_keeps_secret_bearing_units_and_unactivated_gemini_inline() {
    let secret = "sk-TESTONLY0123456789abcdefghijkl";
    let content = format!(r#"{{ "secret": "{secret}", "rows": [1, 2, 3] }}"#);
    let fixture = &FIXTURES[0];
    let body = fixture.render("queue-1", "queue-1", &fixture.wire(&content));
    let reply = native_request("openai_chat", &body, json!({}));
    assert_eq!(reply["output"], body);
    assert_eq!(reply["changed"], false);
    assert!(!reply["receipt"].to_string().contains(secret));

    let fixture = &FIXTURES[3];
    let body = fixture.render("queue-1", "queue-1", r#"{ "rows" : [ 1, 2, 3 ] }"#);
    let reply = native_request("gemini_generate", &body, json!({}));
    assert_eq!(reply["output"], body);
    assert_eq!(reply["reason"], "unsupported_protocol");
    assert_eq!(reply["exact"], false);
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
