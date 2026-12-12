//! Offline simulation metadata is derived from adopted counts, not input heuristics.
use serde_json::{Value, json};
use std::io::Write;
use std::net::TcpListener;
use std::process::{Command, Stdio};

fn simulate(args: &[&str], input: &str) -> Value {
    let root = std::env::temp_dir().join(format!(
        "tokenfold-simulation-metadata-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let trap = format!("http://{}", listener.local_addr().unwrap());
    let mut child = Command::new(env!("CARGO_BIN_EXE_tokenfold"))
        .arg("simulate")
        .args(args)
        .env("TOKENFOLD_DATA_DIR", &root)
        .env("TOKENFOLD_ANALYTICS_ENABLED", "true")
        .env("HTTP_PROXY", &trap)
        .env("HTTPS_PROXY", &trap)
        .env_remove("NO_PROXY")
        .env_remove("TOKENFOLD_SDK_OFF")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty());
    assert!(!root.exists());
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("private-canary"));
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn exact_applied_json_whitespace_is_attributed_without_echoing_input() {
    let input = r#"{ "items" : [ 1, 2, 3, 4, 5 ], "description" : "private-canary" }"#;
    let report = simulate(&["--format", "json"], input);
    assert_eq!(
        report["waste"],
        json!({
            "json_whitespace":{"transform":"json_minify", "tokens_saved":report["would_save"]},
        })
    );
    assert!(report["would_save"].as_u64().is_some_and(|saved| saved > 0));
    assert_eq!(
        report["blocks"],
        json!({
            "input":{"tokens":report["tokens_before"], "exact":true},
        })
    );
    let disabled = simulate(&["--format", "json", "--disable", "json_minify"], input);
    assert_eq!(disabled["waste"], json!({}));
}

#[test]
fn provider_sources_are_attributed_by_role_without_claiming_additivity() {
    let input = json!({
        "model":"gpt-4o",
        "messages":[
            {"role":"system","content":"instruction"},
            {"role":"user","content":"private-canary"},
            {"role":"assistant","content":null,"tool_calls":[
                {"id":"a","type":"function","function":{"name":"probe","arguments":"{}"}}
            ]},
            {"role":"tool","tool_call_id":"a","content":"{ \"items\" : [ 1, 2, 3, 4, 5 ] }"},
        ],
        "tools":[{"type":"function","function":{"name":"probe"}}],
    })
    .to_string();
    let report = simulate(&["--protocol", "openai_chat"], &input);
    assert_eq!(
        report["waste"]["json_whitespace"]["tokens_saved"],
        report["would_save"]
    );
    assert!(report["would_save"].as_u64().is_some_and(|saved| saved > 0));
    let blocks = report["blocks"].as_object().unwrap();
    assert_eq!(
        blocks.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            "assistant",
            "system",
            "tool_definitions",
            "tool_results",
            "user"
        ]
    );
    for block in blocks.values() {
        assert_eq!(block["exact"], true);
        assert!(block["tokens"].as_u64().is_some_and(|tokens| tokens > 0));
    }
    use tokenfold_core::token_estimator::{TiktokenEstimator, TokenEstimator};
    let estimator = TiktokenEstimator::o200k_base().unwrap();
    assert_eq!(
        blocks["user"]["tokens"],
        estimator.count_bytes(br#"{"role":"user","content":"private-canary"}"#),
    );
}

#[test]
fn estimated_and_unavailable_metadata_are_not_reported_as_exact_or_zero() {
    let input = r#"{"contents":[{"role":"model","parts":[{"functionCall":{"name":"probe"}}]},
      {"role":"user","parts":[{"functionResponse":{"name":"probe","response":{ "rows" : [ 1, 2, 3, 4 ] }}},{"text":"private-canary"}]}]}"#;
    let report = simulate(&["--protocol", "gemini_generate"], input);
    assert_eq!(report["exact"], false);
    assert!(report.get("waste").unwrap().is_null());
    let blocks = report["blocks"].as_object().unwrap();
    assert_eq!(
        blocks.keys().map(String::as_str).collect::<Vec<_>>(),
        ["assistant", "tool_results", "user"]
    );
    assert!(blocks.values().all(|block| block["exact"] == false));

    let expired = simulate(
        &["--protocol", "gemini_generate", "--deadline-ms", "0"],
        input,
    );
    assert!(expired.get("blocks").unwrap().is_null());
    assert!(expired.get("waste").unwrap().is_null());

    let many = json!({"model":"gpt-4o", "messages":vec![json!({"role":"user","content":"private-canary"}); 129]});
    let capped = simulate(&["--protocol", "openai_chat"], &many.to_string());
    assert!(capped.get("blocks").unwrap().is_null());
    assert!(
        capped["tokens_before"]
            .as_u64()
            .is_some_and(|count| count > 0)
    );
}

#[test]
fn isolated_lossless_fixtures_populate_only_their_waste_category() {
    let prefix =
        r"C:\fixture workspace\dispatch runbooks\incident backup\deployment references\2026-12-10\";
    let paths = (0..10)
        .map(|id| format!("{prefix}report {id}.md"))
        .collect::<Vec<_>>()
        .join("\r\n");
    let hits = (0..8)
        .map(|id| format!("{prefix}report.md:{id}:hit"))
        .collect::<Vec<_>>()
        .join("\r\n");
    let repeated_line = "repeated dispatch diagnostic preserves trailing space \r\n";
    let repeated_stanza = "inventory stage finished; counters remain stable\r\nnext handoff waits for the dispatcher\r\n \r\n\r\n";
    let repeated_scalar = json!(vec!["consolidated maintenance records await warehouse worker confirmation after inventory reconciliation"; 22]).to_string();

    for (format, representation, transform, category, input) in [
        (
            "json",
            "json",
            "json_minify",
            "json_whitespace",
            r#"{ "records" : [ 1, 2, 3, 4, 5, 6, 7 ] }"#.to_owned(),
        ),
        (
            "json",
            "folded",
            "json_field_fold",
            "repeated_json_fields",
            include_str!("../../../tests/golden/json_field_fold/dispatch_rows.in.json").to_owned(),
        ),
        (
            "json",
            "folded",
            "scalar_array_fold",
            "sparse_scalar_arrays",
            repeated_scalar,
        ),
        (
            "search",
            "json",
            "search_fold",
            "repeated_search_paths",
            hits,
        ),
        ("text", "json", "path_fold", "repeated_path_prefixes", paths),
        (
            "text",
            "json",
            "line_runs",
            "repeated_lines",
            repeated_line.repeat(20),
        ),
        (
            "text",
            "json",
            "stanza_runs",
            "repeated_stanzas",
            repeated_stanza.repeat(12),
        ),
        (
            "build_log",
            "json",
            "log_field_fold",
            "repeated_log_fields",
            include_str!("../../../tests/golden/log_field_fold/dispatch.in.txt").to_owned(),
        ),
    ] {
        let report = simulate(
            &[
                "--format",
                format,
                "--representation",
                representation,
                "--compressors",
                transform,
            ],
            &input,
        );
        let saved = report["would_save"].as_u64().unwrap();
        assert!(saved > 0, "{category}: {report}");
        assert_eq!(
            report["waste"],
            json!({
                category:{"transform":transform, "tokens_saved":saved},
            }),
            "{category}"
        );
    }
}

#[test]
fn an_unadopted_fold_reports_no_positive_waste() {
    let report = simulate(
        &[
            "--format",
            "json",
            "--representation",
            "folded",
            "--compressors",
            "json_field_fold",
        ],
        r#"[{"item":1},{"item":2},{"item":3}]"#,
    );
    assert_eq!(report["would_save"], 0);
    assert_eq!(report["waste"], json!({}));
}

#[test]
fn block_breakdown_recognizes_mixed_anthropic_parts_and_responses_items() {
    let anthropic = r#"{"model":"claude-sonnet-4-6","system":"keep private-canary","messages":[
        {"role":"assistant","content":[{"type":"thinking","thinking":"background","signature":"opaque"},
         {"type":"tool_use","id":"a","name":"probe","input":{}}]},
        {"role":"user","content":[{"type":"text","text":"private-canary"},
         {"type":"tool_result","tool_use_id":"a","content":"ready"}]}]}"#;
    let report = simulate(&["--protocol", "anthropic_messages"], anthropic);
    let blocks = report["blocks"].as_object().unwrap();
    assert_eq!(
        blocks.keys().map(String::as_str).collect::<Vec<_>>(),
        ["assistant", "reasoning", "system", "tool_results", "user"]
    );
    assert!(blocks.values().all(|block| block["exact"] == false));

    let responses = r#"{"model":"gpt-4o","instructions":"private-canary","input":[
       {"type":"message","role":"user","content":"ask"},
       {"type":"reasoning","id":"opaque","encrypted_content":"protected"},
       {"type":"function_call","call_id":"a","name":"probe","arguments":"{}"},
       {"type":"function_call_output","call_id":"a","output":"ready"}]}"#;
    let report = simulate(&["--protocol", "openai_responses"], responses);
    let blocks = report["blocks"].as_object().unwrap();
    assert_eq!(
        blocks.keys().map(String::as_str).collect::<Vec<_>>(),
        ["assistant", "reasoning", "system", "tool_results", "user"]
    );

    let duplicate = r#"{"model":"gpt-4o","messages":[{"role":"user","role":"assistant","content":"private-canary"}]}"#;
    let report = simulate(&["--protocol", "openai_chat"], duplicate);
    assert!(report.get("blocks").unwrap().is_null());
    assert!(report["tokens_before"].is_number());
}
