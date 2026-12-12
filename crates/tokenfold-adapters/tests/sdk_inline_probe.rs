//! W8 native latency spike. Run optimized, on one thread; not a timing assertion in CI.
use serde_json::{Value, json};
use std::{
    fmt::Write,
    time::{Duration, Instant},
};
use tokenfold_adapters::sdk::prepare_request_json;
use tokenfold_adapters::{
    AdapterFormat,
    observation::{Disposition, ObservationPolicy, compress_observations},
};
use tokenfold_core::CompressionPolicy;

const SIZES_KIB: [usize; 5] = [8, 16, 32, 64, 128];
const SAMPLES: usize = 31;

fn request(protocol: &str, body: &str, deadline_ms: u64) -> String {
    json!({"protocol":protocol,"request":body,"options":{"policy":{"deadline_ms":deadline_ms}}})
        .to_string()
}

fn json_rows(n: usize) -> String {
    let row = r#"{ "attempt" : 7, "state" : "queued", "worker" : "北-edge", "durations_ms" : [ 101, 53, 25 ] }"#;
    format!("[{row}{}]", format!(",{row}").repeat(n - 1))
}

fn logs(n: usize) -> String {
    (1..=n)
        .map(|i| format!("[14:28:59] worker={i:06} completed sync phase with 0 errors\n"))
        .collect()
}

fn sized_input(mut body: Value, slot: &str, bytes: usize, payload: fn(usize) -> String) -> String {
    let mut with_rows = |rows| {
        *body.pointer_mut(slot).unwrap() = Value::String(payload(rows));
        body.to_string()
    };
    let first = with_rows(1).len();
    let per_row = with_rows(2).len() - first;
    let mut body = with_rows(1 + (bytes - first) / per_row);
    assert!(body.len() <= bytes);
    body.extend(std::iter::repeat_n(' ', bytes - body.len()));
    body
}

fn dense_responses(bytes: usize) -> String {
    let mut body = String::from(r#"{"model":"gpt-4o","input":["#);
    let mut separator = "";
    for i in 0.. {
        let id = format!("call-{i:04}");
        let call = json!({"type":"function_call","call_id":id,"name":"lookup","arguments":"{}"})
            .to_string();
        let output =
            json!({"type":"function_call_output","call_id":id,"output":json_rows(2)}).to_string();
        if body.len() + separator.len() + call.len() + output.len() + 3 > bytes {
            break;
        }
        write!(body, "{separator}{call},{output}").unwrap();
        separator = ",";
    }
    body.push_str("]}");
    body.extend(std::iter::repeat_n(' ', bytes - body.len()));
    body
}

fn checked_reply(output: &str, original: &str) -> Value {
    let reply: Value = serde_json::from_str(output).unwrap();
    let rendered = reply["output"]
        .as_str()
        .unwrap_or_else(|| panic!("{reply}"));
    assert!(rendered.len() <= original.len());
    if let (Some(before), Some(after)) = (
        reply["tokens_before"].as_u64(),
        reply["tokens_after"].as_u64(),
    ) {
        assert!(after <= before);
    } else {
        assert!(reply["tokens_before"].is_null() && reply["tokens_after"].is_null());
        assert!(reply["would_save"].is_null());
        assert_eq!(reply["changed"], false);
    }
    if reply["changed"] == false {
        assert_eq!(rendered, original);
    }
    if reply["reason"] == "deadline" {
        assert_eq!(reply["changed"], false, "deadline released a candidate");
    }
    reply
}

fn sample(name: &str, protocol: &str, body: String, deadline_ms: u64) {
    let wire = request(protocol, &body, deadline_ms);
    let deadline = prepare_request_json(&request(protocol, &body, 0)).unwrap();
    let refused = checked_reply(&deadline, &body);
    assert_eq!(refused["reason"], "deadline", "{name}");
    assert_eq!(refused["changed"], false);

    let mut samples = [Duration::ZERO; SAMPLES];
    let mut changed = 0;
    let mut deadlines = 0;
    for time in &mut samples {
        let start = Instant::now();
        let output = prepare_request_json(&wire).unwrap();
        *time = start.elapsed();
        let reply = checked_reply(&output, &body);
        changed += usize::from(reply["changed"] == true);
        deadlines += usize::from(reply["reason"] == "deadline");
    }
    samples.sort_unstable();
    let p95 = samples[(SAMPLES * 95).div_ceil(100) - 1].as_micros();
    println!(
        "{name},{},{},{p95},{},{changed},{deadlines}",
        body.len(),
        samples[SAMPLES / 2].as_micros(),
        samples[SAMPLES - 1].as_micros(),
    );
}

fn fixture_bodies() -> (Value, Value) {
    let fixtures: Vec<Value> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/sdk-prepare/requests.json"
    ))
    .unwrap();
    let body = |index: usize| {
        serde_json::from_str(fixtures[index]["call"]["request"].as_str().unwrap()).unwrap()
    };
    (body(0), body(1))
}

fn first_chat(chat: Value) -> String {
    sized_input(chat, "/messages/2/content", 8 * 1024, json_rows)
}

fn first_sample(body: &str, deadline_ms: u64) -> (Duration, bool) {
    let wire = request("openai_chat", body, deadline_ms);
    let start = Instant::now();
    let reply = prepare_request_json(&wire).unwrap();
    let elapsed = start.elapsed();
    let reply = checked_reply(&reply, body);
    println!(
        "deadline_ms={deadline_ms},first_chat_call_us={},reason={},changed={}",
        elapsed.as_micros(),
        reply["reason"],
        reply["changed"]
    );
    (elapsed, reply["changed"] == true)
}

fn probe(deadline_ms: u64) {
    let (chat, anthropic) = fixture_bodies();
    first_sample(&first_chat(chat.clone()), deadline_ms);
    println!("case,body_bytes,p50_us,p95_us,max_us,changed,deadline");
    for kib in SIZES_KIB {
        let size = kib * 1024;
        let fixtures = [
            (
                "chat_json",
                "openai_chat",
                sized_input(chat.clone(), "/messages/2/content", size, json_rows),
            ),
            (
                "chat_protected_prefix",
                "openai_chat",
                sized_input(chat.clone(), "/messages/0/content", size, logs),
            ),
            (
                "anthropic_json",
                "anthropic_messages",
                sized_input(
                    anthropic.clone(),
                    "/messages/1/content/0/content/0/text",
                    size,
                    json_rows,
                ),
            ),
            (
                "anthropic_log",
                "anthropic_messages",
                sized_input(
                    anthropic.clone(),
                    "/messages/1/content/0/content/0/text",
                    size,
                    logs,
                ),
            ),
            (
                "responses_many_units",
                "openai_responses",
                dense_responses(size),
            ),
        ];
        for (name, protocol, body) in fixtures {
            sample(name, protocol, body, deadline_ms);
        }
    }
}

#[test]
#[ignore = "manual Alpha 2 W8 latency spike; run in release mode with one test thread"]
fn sdk_native_inline_probe() {
    probe(250);
}

#[test]
#[ignore = "manual C7 whole-native deadline probe; run this alone in release mode"]
fn sdk_native_deadline_probe() {
    probe(25);
}

#[test]
#[ignore = "manual cold deadline gate; run alone in a fresh optimized process"]
fn sdk_native_cold_deadline_gate() {
    let (elapsed, _) = first_sample(&first_chat(fixture_bodies().0), 25);
    assert!(
        elapsed <= Duration::from_micros(27_500),
        "cold provider request exceeded the 25 ms deadline plus 10%: {elapsed:?}"
    );
}

#[test]
#[ignore = "manual parallel SDK cold deadline gate; run alone in an optimized process"]
fn sdk_parallel_cold_deadline_gate() {
    use std::sync::Barrier;
    use tokenfold_adapters::sdk::{SdkClient, client_prepare_request_json};

    let fixture: Vec<Value> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/sdk-prepare/requests.json"
    ))
    .unwrap();
    let body = fixture[0]["call"]["request"].as_str().unwrap();
    let expected = fixture[0]["expected"]["output"].as_str().unwrap();
    let client = SdkClient::open("{}").unwrap();
    let callers = Barrier::new(4);
    let (optional_fallbacks, hard_refusals) = std::thread::scope(|scope| {
        let lanes: Vec<_> = [false, true, false, true]
            .into_iter()
            .map(|hard| {
                let client = &client;
                let callers = &callers;
                scope.spawn(move || {
                    let mut call: Value =
                        serde_json::from_str(&request("openai_chat", body, 25)).unwrap();
                    if hard {
                        call["options"]["require_target"] = json!(true);
                        call["options"]["target_tokens"] = json!(10_000);
                    }
                    let wire = call.to_string();
                    callers.wait();
                    let start = Instant::now();
                    let result = client_prepare_request_json(client, &wire).unwrap();
                    let elapsed = start.elapsed();
                    let reply: Value = serde_json::from_str(&result).unwrap();
                    println!("hard={hard},elapsed_us={}", elapsed.as_micros());
                    assert!(elapsed <= Duration::from_micros(27_500), "{elapsed:?}");
                    if hard && reply["error"]["code"] == "unknown" {
                        assert!(reply.get("output").is_none());
                        assert!(!result.contains("Keep  this"));
                        (0, 1)
                    } else if !hard && reply["reason"] == "deadline" {
                        assert_eq!(reply["output"], body);
                        assert!(reply["tokens_before"].is_null());
                        assert!(reply["tokens_after"].is_null());
                        (1, 0)
                    } else {
                        assert_eq!(reply["exact"], true, "{reply}");
                        assert_eq!(reply["output"], expected, "{reply}");
                        (0, 0)
                    }
                })
            })
            .collect();
        lanes
            .into_iter()
            .map(|lane| lane.join().unwrap())
            .fold((0, 0), |(fallbacks, refusals), (fallback, refusal)| {
                (fallbacks + fallback, refusals + refusal)
            })
    });
    assert!(optional_fallbacks > 0 && hard_refusals > 0);
    let _ = tokenfold_core::token_estimator::configured_estimator();
    let warm = client_prepare_request_json(&client, &request("openai_chat", body, 25)).unwrap();
    let warm = checked_reply(&warm, body);
    assert_eq!(warm["output"], expected);
    assert_eq!(warm["exact"], true);
}

#[test]
#[ignore = "manual direct adapter cold deadline gate; run alone in an optimized process"]
fn direct_observation_cold_deadline_gate() {
    let body = first_chat(fixture_bodies().0);
    let compression = CompressionPolicy::builder()
        .deadline_ms(25)
        .build()
        .unwrap();
    let observations = ObservationPolicy {
        enabled: true,
        min_content_tokens: 0,
    };
    let start = Instant::now();
    let cold = compress_observations(
        AdapterFormat::OpenAiChat,
        body.as_bytes(),
        &observations,
        &compression,
    )
    .unwrap();
    let elapsed = start.elapsed();
    println!(
        "cold_direct_us={},result={:?}",
        elapsed.as_micros(),
        cold.disposition
    );
    assert!(elapsed <= Duration::from_micros(27_500), "{elapsed:?}");
    assert_eq!(cold.disposition, Disposition::Deadline);
    assert_eq!(cold.bytes, body.as_bytes());

    let _ = tokenfold_core::token_estimator::configured_estimator();
    let warm = compress_observations(
        AdapterFormat::OpenAiChat,
        body.as_bytes(),
        &observations,
        &compression,
    )
    .unwrap();
    assert!(warm.disposition.is_compressed(), "{:?}", warm.disposition);
}

#[test]
#[ignore = "run alone in a fresh release test process to measure tokenizer startup"]
fn sdk_native_preinitialized_deadline_probe() {
    let body = first_chat(fixture_bodies().0);
    let start = Instant::now();
    let info = tokenfold_core::token_estimator::configured_estimator().info();
    println!(
        "encoder={},initialization_us={}",
        info.backend,
        start.elapsed().as_micros()
    );
    assert_eq!(info.model.as_deref(), Some("o200k_base"));
    let (_, changed) = first_sample(&body, 25);
    assert!(
        changed,
        "an already initialized tokenizer must not wait for startup"
    );
}
