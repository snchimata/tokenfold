use std::io::Write;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use tokenfold_core::{DecodeFormat, decode};

fn bash_output(stdout: &str) -> Value {
    // Synthetic event using the documented Claude Code Bash output shape.
    json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_use_id": "toolu_synthetic_fixture",
        "tool_input": { "command": "fixture command (not executed by the hook)" },
        "tool_response": {
            "stdout": stdout,
            "stderr": "notice: initialization used a fallback\r\n",
            "interrupted": false,
            "isImage": false,
        },
    })
}

fn repeated_stdout() -> String {
    "INFO cache warm: worker ready for the next request — 東京\r\n".repeat(96)
}

fn run_hook(input: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_tokenfold"))
        .args(["hook", "claude-posttool"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A refused input may close stdin before the full payload has been read.
    let _ = child.stdin.take().unwrap().write_all(input);
    child.wait_with_output().unwrap()
}

#[test]
fn claude_posttool_folds_only_stdout_with_an_exact_lossless_round_trip() {
    let original = repeated_stdout();
    for flag in [None, Some(false)] {
        let mut event = bash_output(&original);
        if let Some(value) = flag {
            event["tool_response"]["noOutputExpected"] = json!(value);
        }
        let output = run_hook(&serde_json::to_vec(&event).unwrap());
        assert!(
            output.status.success(),
            "hook exit {:?}: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stderr.is_empty());
        let wire: Value = serde_json::from_slice(&output.stdout).unwrap();
        let mut replacement = wire["hookSpecificOutput"]["updatedToolOutput"].clone();
        let folded_stdout = replacement["stdout"].as_str().unwrap();
        assert!(folded_stdout.len() < original.len());
        assert_eq!(
            decode(folded_stdout.as_bytes(), DecodeFormat::Text).unwrap(),
            original.as_bytes()
        );
        assert_eq!(
            wire,
            json!({"hookSpecificOutput": {
                "hookEventName": "PostToolUse", "updatedToolOutput": replacement,
            }})
        );
        replacement["stdout"] = json!(original);
        assert_eq!(replacement, event["tool_response"]);
    }
}

#[test]
fn claude_posttool_silently_preserves_unsupported_or_ambiguous_events() {
    let mut cases = vec![
        ("malformed", br#"{"tool_response": "#.to_vec()),
        (
            "no savings",
            serde_json::to_vec(&bash_output("ok")).unwrap(),
        ),
    ];
    let stdout = repeated_stdout();
    cases.push((
        "secret in otherwise foldable stdout",
        serde_json::to_vec(&bash_output(&format!(
            "{stdout}sk-proj-synthetic_example-project-key\r\n"
        )))
        .unwrap(),
    ));
    for (name, key, value) in [
        (
            "prior or non-success event",
            "hook_event_name",
            json!("PostToolUseFailure"),
        ),
        ("unknown tool", "tool_name", json!("SomeOtherTool")),
        ("failed tool output", "tool_response", json!(stdout)),
    ] {
        let mut event = bash_output(&stdout);
        event[key] = value;
        cases.push((name, serde_json::to_vec(&event).unwrap()));
    }
    for (name, key, value) in [
        ("quiet command", "noOutputExpected", json!(true)),
        ("malformed output flag", "noOutputExpected", json!("false")),
        ("image", "isImage", json!(true)),
        ("interrupted", "interrupted", json!(true)),
        ("persisted output", "persistedOutputPath", json!("not-read")),
        ("opaque stderr", "stderr", json!([])),
        (
            "secret outside replaced stdout",
            "stderr",
            json!("sk-proj-synthetic_example-project-key"),
        ),
    ] {
        let mut event = bash_output(&stdout);
        event["tool_response"][key] = value;
        cases.push((name, serde_json::to_vec(&event).unwrap()));
    }
    let event = serde_json::to_vec(&bash_output(&stdout)).unwrap();
    let mut duplicate = br#"{"tool_name":"Bash","#.to_vec();
    duplicate.extend_from_slice(&event[1..]);
    cases.push(("duplicate managed key", duplicate));
    cases.push((
        "oversized even when compressible",
        serde_json::to_vec(&bash_output(&"x\n".repeat(128 * 1024))).unwrap(),
    ));

    for (name, input) in cases {
        let output = run_hook(&input);
        assert!(
            output.status.success(),
            "{name}: exit {:?}",
            output.status.code()
        );
        assert!(output.stdout.is_empty(), "{name}: rewrote the result");
        assert!(output.stderr.is_empty(), "{name}: printed diagnostics");
    }
}
