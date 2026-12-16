//! Black-box contract tests for `tokenfold mcp serve`: newline-delimited
//! JSON-RPC 2.0 over stdio, `initialize`/`tools/list`/`tools/call` for `tokenfold_compress` and
//! `tokenfold_inspect`, and notifications (no `id`) never getting a response.

use serde_json::json;

#[path = "../../../tests/fixtures/sdk-prepare/provider_parity.rs"]
mod provider_parity;

#[test]
fn cli_and_mcp_preserve_patterns_warn_and_leave_matching_arrays_inline() {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let rows: Vec<_> = (0..14)
        .map(|index| {
            json!({
                "id": index, "note": format!("{}{}", "fixture detail, ".repeat(55),
                    if index == 9 { "\ninline-only-tag" } else { "" }),
            })
        })
        .collect();
    let input = json!({"rows": rows});
    let text = input.to_string();
    let root = unique_temp_path("row_preservation");
    let pattern = "(?m)^inline-only-tag$";
    let mut child = Command::new(bin())
        .args([
            "compress",
            "--format",
            "json",
            "--fidelity",
            "reversible",
            "--keep-ratio",
            "0.12",
            "--preserve-pattern",
            pattern,
        ])
        .env("TOKENFOLD_RETRIEVAL_STORE_PATH", &root)
        .env("TOKENFOLD_ANALYTICS_ENABLED", "false")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let cli_receipt: tokenfold_core::report::CompressionReport =
        serde_json::from_slice(&result.stderr).unwrap();
    assert!(cli_receipt.protected_rows_preserved());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&result.stdout).unwrap(),
        input
    );

    let msg = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":"tokenfold_compress","arguments":{"content":text,"format":"json","fidelity":"reversible",
            "pruning":{"keep_ratio":0.12},"preserve_patterns":[pattern]}}});
    let replies = run_mcp_with_env(
        &format!("{msg}\n"),
        &[
            ("TOKENFOLD_RETRIEVAL_STORE_PATH", root.to_str().unwrap()),
            ("TOKENFOLD_ANALYTICS_ENABLED", "false"),
        ],
    );
    let reply = &replies[0]["result"]["structuredContent"];
    let receipt: tokenfold_core::report::CompressionReport =
        serde_json::from_value(reply["report"].clone()).unwrap();
    assert!(receipt.protected_rows_preserved());
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(reply["content"].as_str().unwrap()).unwrap(),
        input
    );
    assert!(!root.join("default").exists());
    if root.exists() {
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn retrieval_stats_are_local_to_one_mcp_session_and_do_not_echo_inputs() {
    use tokenfold_core::retrieval_store::RetrievalStore;

    let root = unique_temp_path("retrieve_activity");
    let store = RetrievalStore::filesystem(&root);
    let live = store.store(b"parser original", "host", None).unwrap();
    let expired = store.store(b"expired original", "host", Some(0)).unwrap();
    let too_large = store.store(&[b'x'; 65], "host", None).unwrap();
    let env = [
        ("TOKENFOLD_RETRIEVAL_STORE_PATH", root.to_str().unwrap()),
        ("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "host"),
        ("TOKENFOLD_RETRIEVAL_MAX_RESTORE_BYTES", "64"),
        ("TOKENFOLD_ANALYTICS_ENABLED", "false"),
    ];
    let call = |id, name, arguments| {
        json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
        "params":{"name":name,"arguments":arguments}})
        .to_string()
            + "\n"
    };
    let stats = call(6, "tokenfold_stats", json!({}));
    let messages = [
        call(
            1,
            "tokenfold_retrieve",
            json!({"hash":live.hash,"namespace":"host"}),
        ),
        call(
            2,
            "tokenfold_retrieve",
            json!({"hash":live.hash,"namespace":"host","query":"querycanary"}),
        ),
        call(
            3,
            "tokenfold_retrieve",
            json!({"hash":expired.hash,"namespace":"host"}),
        ),
        call(
            4,
            "tokenfold_retrieve",
            json!({"hash":live.hash,"namespace":"other"}),
        ),
        call(
            5,
            "tokenfold_retrieve",
            json!({"hash":too_large.hash,"namespace":"host"}),
        ),
        stats.clone(),
        call(7, "tokenfold_stats", json!({"window":"1h"})),
    ]
    .concat();
    let replies = run_mcp_with_env(&messages, &env);
    let new_session = run_mcp_with_env(&stats, &env);
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(
        replies[5]["result"]["structuredContent"]["retrieval"],
        json!({"markers":0,"hits":1,"misses":1,"expired":1})
    );
    assert_eq!(
        replies[6]["result"]["structuredContent"]["retrieval"],
        json!({"markers":0,"hits":0,"misses":0,"expired":0})
    );
    assert_eq!(
        new_session[0]["result"]["structuredContent"]["retrieval"],
        json!({"markers":0,"hits":0,"misses":0,"expired":0})
    );
    let serialized = replies[5].to_string();
    assert!(!serialized.contains("parser original"));
    assert!(!serialized.contains("querycanary"));
    assert!(!serialized.contains(&live.hash));
}

#[test]
fn retrieval_query_with_hash_filters_the_named_original_not_the_manifest() {
    use tokenfold_core::retrieval_store::RetrievalStore;

    let root = unique_temp_path("query_by_hash");
    let original = "Résumé parser source\r\nKeep exact bytes.";
    let marker = RetrievalStore::filesystem(&root)
        .store(original.as_bytes(), "host", None)
        .unwrap();
    let requests: String = ["PARSER", "querycanary"]
        .into_iter()
        .enumerate()
        .map(|(i, query)| {
            json!({"jsonrpc":"2.0", "id": i+1, "method":"tools/call", "params":{
                "name":"tokenfold_retrieve", "arguments":{
                    "hash":marker.hash, "namespace":"host", "query":query
                }
            }})
            .to_string()
                + "\n"
        })
        .collect();
    let replies = run_mcp_with_env(
        &requests,
        &[
            ("TOKENFOLD_RETRIEVAL_STORE_PATH", root.to_str().unwrap()),
            ("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "host"),
        ],
    );
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(
        replies[0]["result"]["structuredContent"]["content"],
        original
    );
    assert_eq!(
        replies[1]["result"]["structuredContent"]["status"],
        "missing"
    );
    assert!(
        replies[1]["result"]["structuredContent"]
            .get("content")
            .is_none()
    );
    assert!(!replies[1].to_string().contains("querycanary"));
}

#[test]
fn evidence_search_requires_host_publication_and_honors_total_restore_budget() {
    let root = unique_temp_path("search");
    let manifest_path = unique_temp_path("search_manifest");
    let store = tokenfold_core::retrieval_store::RetrievalStore::filesystem(&root);
    let approved = store
        .store(b"parser failed on token stream", "host", Some(3600))
        .unwrap();
    let _private = store
        .store(b"parser confidential unpublished", "host", Some(3600))
        .unwrap();
    std::fs::write(
        &manifest_path,
        json!({"version":1,"namespaces":{"host":[approved.hash]}}).to_string(),
    )
    .unwrap();
    let request = json!({"jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{
        "name":"tokenfold_retrieve", "arguments":{"query":"parser", "namespace":"host"}
    }})
    .to_string()
        + "\n";
    let envs = [
        ("TOKENFOLD_RETRIEVAL_STORE_PATH", root.to_str().unwrap()),
        (
            "TOKENFOLD_RETRIEVAL_SEARCH_MANIFEST",
            manifest_path.to_str().unwrap(),
        ),
        ("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "host"),
    ];
    let responses = run_mcp_with_env(&request, &envs);
    let result = &responses[0]["result"]["structuredContent"];
    assert_eq!(result["status"], "found");
    assert_eq!(result["hits"].as_array().unwrap().len(), 1);
    assert_eq!(result["hits"][0]["hash"], approved.hash);
    let mut bounded = envs.to_vec();
    bounded.push(("TOKENFOLD_RETRIEVAL_MAX_RESTORE_BYTES", "1"));
    let responses = run_mcp_with_env(&request, &bounded);
    let result = &responses[0]["result"]["structuredContent"];
    assert_eq!(result["status"], "over_budget");
    assert!(result["hits"].as_array().unwrap().is_empty());
    let unauthorized = request.replace("\"namespace\":\"host\"", "\"namespace\":\"other\"");
    let responses = run_mcp_with_env(&unauthorized, &envs);
    assert_eq!(
        responses[0]["result"]["structuredContent"]["status"],
        "unauthorized"
    );
    let missing = request.replace("parser", "nonmatchingword");
    let responses = run_mcp_with_env(&missing, &envs);
    assert_eq!(
        responses[0]["result"]["structuredContent"]["status"],
        "no_match"
    );
    let mut invalid = envs.to_vec();
    invalid.push(("TOKENFOLD_RETRIEVAL_MAX_RESTORE_BYTES", "invalid"));
    assert_eq!(
        run_mcp_with_env(&request, &invalid)[0]["result"]["isError"],
        true
    );
    // Removing publication takes effect on the next process/query, without stale index hits.
    std::fs::write(
        &manifest_path,
        json!({"version":1,"namespaces":{}}).to_string(),
    )
    .unwrap();
    assert_eq!(
        run_mcp_with_env(&request, &envs)[0]["result"]["structuredContent"]["status"],
        "no_match"
    );
    std::fs::write(
        &manifest_path,
        json!({"version":2,"namespaces":{}}).to_string(),
    )
    .unwrap();
    assert_eq!(
        run_mcp_with_env(&request, &envs)[0]["result"]["isError"],
        true
    );
    std::fs::remove_dir_all(root).unwrap();
    std::fs::remove_file(manifest_path).unwrap();
}
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tokenfold")
}

/// Spawns `tokenfold mcp serve` with `envs` set on the child process only (never the test
/// process's own environment), writes `requests` (already newline-delimited) to stdin, closes
/// stdin, and parses each non-empty stdout line as a JSON-RPC message.
fn run_mcp_with_env(requests: &str, envs: &[(&str, &str)]) -> Vec<serde_json::Value> {
    run_mcp_in_dir(requests, envs, None, &[])
}

fn run_mcp_in_dir(
    requests: &str,
    envs: &[(&str, &str)],
    dir: Option<&Path>,
    args: &[&str],
) -> Vec<serde_json::Value> {
    let mut cmd = Command::new(bin());
    if let Some(dir) = dir {
        cmd.current_dir(dir);
    }
    cmd.args(["mcp", "serve"])
        .args(args)
        .env_remove("TOKENFOLD_DATA_DIR")
        .env_remove("TOKENFOLD_CONFIG_DIR")
        .env_remove("TOKENFOLD_CONFIG")
        .env_remove("TOKENFOLD_ANALYTICS_LEDGER_DB")
        .env_remove("TOKENFOLD_MCP_READ")
        .env_remove("TOKENFOLD_MCP_READ_ROOTS")
        .env("XDG_DATA_HOME", unique_temp_path("isolated_data"))
        .env("TOKENFOLD_ANALYTICS_RETENTION_DAYS", "36500")
        .env("TOKENFOLD_ANALYTICS_ENABLED", "false");
    for (key, value) in envs {
        cmd.env(key, value);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(requests.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn run_mcp(requests: &str) -> Vec<serde_json::Value> {
    run_mcp_with_env(requests, &[])
}

fn read_calls(arguments: &[serde_json::Value]) -> String {
    let mut requests = json!({"jsonrpc":"2.0", "id":0, "method":"tools/list"}).to_string();
    for (i, arguments) in arguments.iter().enumerate() {
        requests.push('\n');
        requests.push_str(
            &json!({"jsonrpc":"2.0", "id":i+1, "method":"tools/call",
            "params":{"name":"tokenfold_read", "arguments":arguments}})
            .to_string(),
        );
    }
    requests.push('\n');
    requests
}

#[test]
fn mcp_read_is_hidden_and_cannot_be_called_without_exact_opt_in() {
    let requests = read_calls(&[json!({"path":"any.txt"})]);
    for enabled in ["", "true", "0"] {
        let replies = run_mcp_with_env(&requests, &[("TOKENFOLD_MCP_READ", enabled)]);
        assert!(
            replies[0]["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .all(|tool| tool["name"] != "tokenfold_read")
        );
        assert_eq!(replies[1]["error"]["code"], -32602);
    }
}

#[test]
fn mcp_read_preserves_workspace_text_and_returns_a_redacted_receipt() {
    let temp = unique_temp_path("workspace_read");
    let first = temp.join("first");
    let second = temp.join("second");
    std::fs::create_dir_all(first.join("nested")).unwrap();
    std::fs::create_dir_all(second.join("nested")).unwrap();
    let text = "  café\r\nsecond line  \n\n";
    let marker = "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789abcd";
    std::fs::write(first.join("nested/notes.txt"), text).unwrap();
    std::fs::write(
        second.join("nested/notes.txt"),
        format!("start\n{marker}\nend\n"),
    )
    .unwrap();
    let roots = std::env::join_paths([first, second]).unwrap();
    let replies = run_mcp_with_env(
        &read_calls(&[
            json!({"path":"nested/notes.txt"}),
            json!({"path":"nested/notes.txt", "root":1}),
        ]),
        &[
            ("TOKENFOLD_MCP_READ", "1"),
            ("TOKENFOLD_MCP_READ_ROOTS", roots.to_str().unwrap()),
        ],
    );
    std::fs::remove_dir_all(temp).unwrap();

    let read_tool = replies[0]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "tokenfold_read")
        .expect("missing read tool");
    assert_eq!(read_tool["annotations"]["readOnlyHint"], true);
    let plain = &replies[1]["result"]["structuredContent"];
    assert_eq!(plain["content"], text, "{}", replies[1]);
    let report = &plain["report"];
    assert!(report["original_tokens"].as_u64().unwrap() > 0);
    assert_eq!(report["original_tokens"], report["compressed_tokens"]);
    assert!(!report.to_string().contains("notes.txt"));
    let redacted = &replies[2]["result"]["structuredContent"];
    let output = redacted["content"].as_str().unwrap();
    assert!(output.starts_with("start\n") && output.ends_with("\nend\n"));
    assert!(!replies[2].to_string().contains(marker));
    let receipt: tokenfold_core::report::CompressionReport =
        serde_json::from_value(redacted["report"].clone()).unwrap();
    assert!(receipt.redaction_applied());
}

#[test]
fn mcp_read_refuses_paths_links_binary_and_oversized_files_without_echo() {
    let temp = unique_temp_path("workspace_refusal");
    let root = temp.join("root");
    std::fs::create_dir_all(root.join("directory")).unwrap();
    let outside = temp.join("outside.txt");
    std::fs::write(&outside, "unapproved-canary").unwrap();
    std::fs::hard_link(&outside, root.join("hard.txt")).unwrap();
    std::fs::write(root.join("binary.txt"), [b'a', 0, b'b']).unwrap();
    std::fs::write(root.join("invalid-utf8.txt"), [0xff]).unwrap();
    #[cfg(not(target_vendor = "apple"))]
    {
        std::fs::create_dir(root.join("directory/..namedfork")).unwrap();
        std::fs::write(
            root.join("directory/..namedfork/stream"),
            "not a plain path",
        )
        .unwrap();
    }
    std::fs::File::create(root.join("large.txt"))
        .unwrap()
        .set_len(256 * 1024 + 1)
        .unwrap();
    let mut arguments = vec![
        json!({"path":"../outside.txt"}),
        json!({"path":"directory/../../outside.txt"}),
        json!({"path":"directory/./outside.txt"}),
        json!({"path":"directory//outside.txt"}),
        json!({"path":outside}),
        json!({"path":"C:outside.txt"}),
        json!({"path":"hard.txt:stream"}),
        json!({"path":"directory/..namedfork/stream"}),
        json!({"path":"directory\\..\\outside.txt"}),
        json!({"path":"directory"}),
        json!({"path":"hard.txt"}),
        json!({"path":"binary.txt"}),
        json!({"path":"invalid-utf8.txt"}),
        json!({"path":"large.txt"}),
        json!({"path":"outside.txt", "root":1}),
        json!({"path":"outside.txt", "root":null}),
        json!({"path":"outside.txt", "root_path":temp}),
    ];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, root.join("symlink.txt")).unwrap();
        std::os::unix::fs::symlink(&temp, root.join("linked-dir")).unwrap();
        arguments.push(json!({"path":"symlink.txt"}));
        arguments.push(json!({"path":"linked-dir/outside.txt"}));
    }
    #[cfg(windows)]
    {
        // Unlike a Windows symlink, a local junction does not require elevation.
        let out = Command::new("powershell.exe")
            .args([
                "-NoProfile", "-NonInteractive", "-Command",
                "$ErrorActionPreference='Stop'; New-Item -ItemType Junction -Path $env:TF_TEST_LINK -Target $env:TF_TEST_TARGET | Out-Null",
            ])
            .env("TF_TEST_LINK", root.join("linked-dir"))
            .env("TF_TEST_TARGET", &temp)
            .output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        arguments.push(json!({"path":"linked-dir/outside.txt"}));
    }
    let replies = run_mcp_with_env(
        &read_calls(&arguments),
        &[
            ("TOKENFOLD_MCP_READ", "1"),
            ("TOKENFOLD_MCP_READ_ROOTS", root.to_str().unwrap()),
        ],
    );
    #[cfg(windows)]
    std::fs::remove_dir(root.join("linked-dir")).unwrap();
    std::fs::remove_dir_all(&temp).unwrap();
    assert_eq!(replies.len(), arguments.len() + 1);
    for (args, reply) in arguments.iter().zip(&replies[1..]) {
        assert_eq!(reply["result"]["isError"], true, "{args}: {reply}");
        assert!(reply["result"].get("structuredContent").is_none());
        let reply = reply.to_string();
        assert!(!reply.contains("outside.txt") && !reply.contains("unapproved-canary"));
        if args["path"] == "directory/..namedfork/stream" {
            assert!(reply.contains("path must be relative to a configured workspace root"));
        }
    }
}

#[test]
fn mcp_read_rejects_invalid_root_configuration_without_echo() {
    let missing = unique_temp_path("absent_root");
    for roots in ["", "untrusted-relative-root", missing.to_str().unwrap()] {
        let out = Command::new(bin())
            .args(["mcp", "serve"])
            .env_remove("TOKENFOLD_CONFIG")
            .env("TOKENFOLD_MCP_READ", "1")
            .env("TOKENFOLD_MCP_READ_ROOTS", roots)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(error.contains("TOKENFOLD_MCP_READ_ROOTS"), "{error}");
        if !roots.is_empty() {
            assert!(!error.contains(roots));
        }
    }
}

#[test]
fn cli_and_mcp_match_the_lossless_sdk_goldens_and_receipts() {
    let fixtures: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/sdk-prepare/lossless.json"
    ))
    .unwrap();
    let config = unique_temp_path("lossless_parity_config");
    let config_env = ("TOKENFOLD_CONFIG_DIR", config.to_str().unwrap());
    let mut requests = String::new();
    let mut expected = Vec::new();
    for (id, fixture) in fixtures.iter().enumerate() {
        let call = &fixture["call"];
        let label = fixture["name"].as_str().unwrap();
        let input = &call["input"];
        // These transports accept text; typed fixtures enter as compact data, not messages.
        let text = input["text"]
            .as_str()
            .map_or_else(|| input["value"].to_string(), str::to_owned);
        let format = call["options"]["format"].as_str().unwrap_or("json");
        let representation = call["options"]["representation"].as_str().unwrap_or("json");
        let oracle: serde_json::Value =
            serde_json::from_str(&tokenfold_core::sdk::prepare_json(&call.to_string()).unwrap())
                .unwrap();
        assert_eq!(oracle["output"], fixture["expected"]["output"], "{label}");

        let mut cli = Command::new(bin())
            .args([
                "compress",
                "--format",
                format,
                "--representation",
                representation,
                "--fidelity",
                "lossless",
            ])
            .env_remove("TOKENFOLD_CONFIG")
            .env(config_env.0, config_env.1)
            .env("TOKENFOLD_ANALYTICS_ENABLED", "false")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        cli.stdin
            .take()
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
        let cli = cli.wait_with_output().unwrap();
        assert!(cli.status.success(), "{label}: {:?}", cli.status);
        assert_eq!(
            cli.stdout,
            oracle["output"].as_str().unwrap().as_bytes(),
            "{label}"
        );
        let report: serde_json::Value = serde_json::from_slice(&cli.stderr).unwrap();
        assert_eq!(report, oracle["receipt"], "{label}: CLI");

        requests.push_str(
            &json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
                "name":"tokenfold_compress",
                "arguments":{"content":text,"format":format,"representation":representation,
                             "fidelity":"lossless"}
            }})
            .to_string(),
        );
        requests.push('\n');
        expected.push((label, oracle));
    }
    let replies = run_mcp_with_env(&requests, &[config_env]);
    assert_eq!(replies.len(), expected.len());
    for (id, (reply, (label, oracle))) in replies.iter().zip(expected).enumerate() {
        assert_eq!(reply["id"], id, "{label}");
        let result = &reply["result"]["structuredContent"];
        assert_eq!(result["content"], oracle["output"], "{label}: MCP");
        assert_eq!(result["report"], oracle["receipt"], "{label}: MCP");
    }
}

#[test]
fn cli_and_mcp_explicit_provider_formats_match_sdk_unit_goldens() {
    let fixtures: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/sdk-prepare/requests.json"
    ))
    .unwrap();
    let config = unique_temp_path("provider_parity_config");
    let config_env = ("TOKENFOLD_CONFIG_DIR", config.to_str().unwrap());
    let mut requests = String::new();
    let mut expected = Vec::new();
    for (id, fixture) in fixtures.iter().enumerate() {
        let call = &fixture["call"];
        let label = fixture["name"].as_str().unwrap();
        let text = call["request"].as_str().unwrap();
        let format = provider_parity::format(call);
        let oracle: serde_json::Value = serde_json::from_str(
            &tokenfold_adapters::sdk::prepare_request_json(&call.to_string()).unwrap(),
        )
        .unwrap();
        assert_eq!(oracle["output"], fixture["expected"]["output"], "{label}");

        let mut cli = Command::new(bin())
            .args(["compress", "--format", format, "--fidelity", "lossless"])
            .env_remove("TOKENFOLD_CONFIG")
            .env(config_env.0, config_env.1)
            .env("TOKENFOLD_ANALYTICS_ENABLED", "false")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        cli.stdin
            .take()
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
        let cli = cli.wait_with_output().unwrap();
        assert!(cli.status.success(), "{label}: {:?}", cli.status);
        assert_eq!(
            String::from_utf8(cli.stdout).unwrap(),
            oracle["output"].as_str().unwrap(),
            "{label}: CLI bytes"
        );
        let report = serde_json::from_slice(&cli.stderr).unwrap();
        provider_parity::assert_receipt(&report, &oracle["receipt"], label);

        requests.push_str(
            &json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
                "name":"tokenfold_compress",
                "arguments":{"content":text,"format":format,"fidelity":"lossless"}
            }})
            .to_string(),
        );
        requests.push('\n');
        expected.push((id, label, oracle));
    }
    let replies = run_mcp_with_env(&requests, &[config_env]);
    assert_eq!(replies.len(), expected.len());
    for (reply, (id, label, oracle)) in replies.iter().zip(expected) {
        assert_eq!(reply["id"], id, "{label}");
        let result = &reply["result"]["structuredContent"];
        assert_eq!(result["content"], oracle["output"], "{label}: MCP bytes");
        provider_parity::assert_receipt(&result["report"], &oracle["receipt"], label);
    }
}

#[test]
fn mcp_shared_roots_supply_host_configuration_and_retrieval() {
    let root = unique_temp_path("mcp_shared_roots");
    let config = root.join("config");
    let data = root.join("data");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("config.toml"), "[policy]\ndeadline_ms = 0\n").unwrap();
    let source = b"original stored in the Tokenfold data root";
    let store = tokenfold_core::retrieval_store::RetrievalStore::filesystem(data.join("retrieve"));
    let marker = store.store(source, "default", None).unwrap();
    let call = |id, name, arguments| {
        serde_json::json!({
            "jsonrpc":"2.0", "id":id, "method":"tools/call", "params":{"name":name,"arguments":arguments}
        })
    };
    let requests = format!(
        "{}\n{}\n",
        call(
            1,
            "tokenfold_compress",
            serde_json::json!({"content":"{ \"k\": true }","format":"json"})
        ),
        call(
            2,
            "tokenfold_retrieve",
            serde_json::json!({"hash":marker.hash})
        ),
    );
    let replies = run_mcp_with_env(
        &requests,
        &[
            ("TOKENFOLD_CONFIG_DIR", config.to_str().unwrap()),
            ("TOKENFOLD_DATA_DIR", data.to_str().unwrap()),
        ],
    );
    assert_eq!(
        replies[0]["result"]["structuredContent"]["report"]["bypass"]["reason"],
        "deadline"
    );
    assert_eq!(
        replies[1]["result"]["structuredContent"]["content"],
        std::str::from_utf8(source).unwrap()
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn pruning_and_retrieval_share_the_host_configured_store_after_restart() {
    let root = unique_temp_path("pruning_host_store");
    let store_path = root.join("retrieve");
    let content = include_str!("../../../examples/incident_feed.json");
    let request = json!({"jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{
        "name":"tokenfold_compress", "arguments":{
            "content":content, "format":"json", "target_tokens":50, "fidelity":"reversible",
            "pruning":{"keep_ratio":0.05, "retrieval_namespace":"host"}
        }
    }});
    let envs = [
        (
            "TOKENFOLD_RETRIEVAL_STORE_PATH",
            store_path.to_str().unwrap(),
        ),
        ("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "host"),
        ("TOKENFOLD_RETRIEVAL_TTL_SECONDS", "86400"),
    ];
    let responses = run_mcp_with_env(&format!("{request}\n"), &envs);
    let result = &responses[0]["result"]["structuredContent"];
    assert_eq!(result["report"]["fidelity"], "reversible");
    assert_eq!(result["report"]["retrieval"]["ttl_seconds"], 86_400);
    let compressed: serde_json::Value =
        serde_json::from_str(result["content"].as_str().unwrap()).unwrap();
    fn find_ref(value: &serde_json::Value) -> Option<serde_json::Value> {
        if value.get("$tf_ref").is_some() {
            return Some(value.clone());
        }
        match value {
            serde_json::Value::Array(values) => values.iter().find_map(find_ref),
            serde_json::Value::Object(values) => values.values().find_map(find_ref),
            _ => None,
        }
    }
    let marker = find_ref(&compressed).expect("expected a recoverable dropped row");
    let request = json!({"jsonrpc":"2.0", "id":2, "method":"tools/call", "params":{
        "name":"tokenfold_retrieve", "arguments":{"marker":marker.to_string()}
    }});
    let responses = run_mcp_with_env(&format!("{request}\n"), &envs);
    let restored = &responses[0]["result"]["structuredContent"];
    assert_eq!(restored["status"], "found");
    assert_eq!(
        restored["strategies"],
        json!([{"id":"json_prune","version":"1.3.0"}])
    );
    let row: serde_json::Value =
        serde_json::from_str(restored["content"].as_str().unwrap()).unwrap();
    let original: serde_json::Value = serde_json::from_str(content).unwrap();
    assert!(original["events"].as_array().unwrap().contains(&row));

    let restore_wire = json!({
        "text": result["content"],
        "store": {"data_dir":root,"namespace":"host"}
    })
    .to_string();
    let sdk_restore = || -> serde_json::Value {
        serde_json::from_str(&tokenfold_core::sdk::restore_json(&restore_wire).unwrap()).unwrap()
    };
    assert_eq!(sdk_restore(), json!({"output":original.to_string()}));

    // Advance one persisted marker past its TTL without sleeping or changing a process clock.
    let hash = marker["$tf_ref"]["hash"].as_str().unwrap();
    let path = store_path.join("host").join(format!("{hash}.meta.json"));
    let mut metadata: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(metadata["ttl_seconds"], 86_400);
    metadata["stored_at_unix"] = json!(0);
    std::fs::write(path, serde_json::to_vec(&metadata).unwrap()).unwrap();

    let responses = run_mcp_with_env(&format!("{request}\n"), &envs);
    assert_eq!(
        responses[0]["result"]["structuredContent"],
        json!({"status":"expired","source":"local_mcp"})
    );
    let cli = Command::new(bin())
        .args(["retrieve", "--retrieval-namespace", "host", hash])
        .envs(envs)
        .env_remove("TOKENFOLD_CONFIG")
        .env("TOKENFOLD_CONFIG_DIR", root.join("config"))
        .output()
        .unwrap();
    assert_eq!(cli.status.code(), Some(8));
    assert!(cli.stdout.is_empty());
    assert!(
        String::from_utf8(cli.stderr)
            .unwrap()
            .contains("has expired")
    );
    let reply = sdk_restore();
    assert_eq!(reply["error"]["code"], "expired");
    assert!(reply.get("output").is_none());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn mcp_refuses_invalid_or_too_short_host_retention_before_publishing() {
    let store_path = unique_temp_path("pruning_bad_ttl");
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":"tokenfold_compress","arguments":{
            "content":include_str!("../../../examples/incident_feed.json"),
            "pruning":{"keep_ratio":0.05}
        }
    }});
    for value in ["86399", "not-a-duration"] {
        let responses = run_mcp_with_env(
            &format!("{request}\n"),
            &[
                (
                    "TOKENFOLD_RETRIEVAL_STORE_PATH",
                    store_path.to_str().unwrap(),
                ),
                ("TOKENFOLD_RETRIEVAL_TTL_SECONDS", value),
            ],
        );
        assert_eq!(responses[0]["result"]["isError"], true, "{value}");
        assert!(responses[0]["result"]["structuredContent"].is_null());
        assert!(!store_path.exists());
    }
}

#[test]
fn mcp_ttl_flag_overrides_invalid_host_environment() {
    let store_path = unique_temp_path("pruning_flag_ttl");
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":"tokenfold_compress","arguments":{
            "content":include_str!("../../../examples/incident_feed.json"),
            "pruning":{"keep_ratio":0.05,"ttl_seconds":0}
        }
    }});
    let replies = run_mcp_in_dir(
        &format!("{request}\n"),
        &[
            (
                "TOKENFOLD_RETRIEVAL_STORE_PATH",
                store_path.to_str().unwrap(),
            ),
            ("TOKENFOLD_RETRIEVAL_TTL_SECONDS", "not-a-duration"),
        ],
        None,
        &["--retrieval-ttl-secs", "172800"],
    );
    assert_eq!(
        replies[0]["result"]["structuredContent"]["report"]["retrieval"]["ttl_seconds"],
        172_800
    );
    std::fs::remove_dir_all(store_path).unwrap();
}

#[test]
fn pruning_cannot_override_the_trusted_host_store_or_namespace() {
    let store_path = unique_temp_path("trusted_store");
    let other_path = unique_temp_path("untrusted_store");
    for pruning in [
        json!({"keep_ratio":0.05, "retrieval_store":other_path, "retrieval_namespace":"host"}),
        json!({"keep_ratio":0.05, "retrieval_namespace":"other"}),
    ] {
        let request = json!({"jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{
            "name":"tokenfold_compress", "arguments":{"content":"{}", "format":"json", "pruning":pruning}
        }});
        let responses = run_mcp_with_env(
            &format!("{request}\n"),
            &[
                (
                    "TOKENFOLD_RETRIEVAL_STORE_PATH",
                    store_path.to_str().unwrap(),
                ),
                ("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "host"),
            ],
        );
        assert_eq!(responses[0]["result"]["isError"], true);
    }
    assert!(!store_path.exists());
    assert!(!other_path.exists());
}

fn unique_temp_path(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "tokenfold_mcp_test_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

#[test]
fn initialize_and_tools_list_contract() {
    let requests = format!(
        "{}\n{}\n{}\n",
        serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05"}}),
        serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
    );
    let responses = run_mcp(&requests);

    assert_eq!(
        responses.len(),
        2,
        "the id-less notification must not get a response: {responses:?}"
    );
    assert_eq!(responses[0]["id"], 1);
    assert_eq!(responses[0]["result"]["serverInfo"]["name"], "tokenfold");

    assert_eq!(responses[1]["id"], 2);
    let tools = responses[1]["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"tokenfold_compress"));
    assert!(names.contains(&"tokenfold_inspect"));
    // The retrieval store and stats ledger now exist, so both are wired and listed.
    assert!(names.contains(&"tokenfold_retrieve"));
    assert!(names.contains(&"tokenfold_stats"));
    for tool in tools {
        let properties = &tool["inputSchema"]["properties"];
        match tool["name"].as_str() {
            Some("tokenfold_compress") => {
                assert_eq!(properties["agent_label"]["maxLength"], 128);
                assert_eq!(properties["session_id"]["type"], "string");
            }
            Some("tokenfold_inspect") => assert!(properties.get("agent_label").is_none()),
            Some("tokenfold_stats") => assert_eq!(
                properties["group_by"]["enum"],
                json!(["session", "agent", "session_agent"])
            ),
            _ => {}
        }
    }
}

#[test]
fn detect_tool_is_listed_and_requires_string_content() {
    let responses = run_mcp("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n");
    let tool = responses[0]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "tokenfold_detect")
        .expect("tokenfold_detect must be discoverable");
    assert_eq!(
        tool["inputSchema"]["required"],
        serde_json::json!(["content"])
    );
    assert_eq!(
        tool["inputSchema"]["properties"]["content"]["type"],
        "string"
    );
}

#[test]
fn detect_tool_returns_only_the_kind_without_writing_a_ledger() {
    let ledger = unique_temp_path("detect-ledger.db");
    let content = "fn main() { println!(\"PRIVATE_FIXTURE\"); }";
    let mut requests = String::new();
    for (id, arguments) in [
        (1, serde_json::json!({ "content": content })),
        (2, serde_json::json!({})),
        (3, serde_json::json!({ "content": 42 })),
    ] {
        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {"name": "tokenfold_detect", "arguments": arguments},
        });
        requests.push_str(&format!("{request}\n"));
    }
    let responses = run_mcp_with_env(
        &requests,
        &[
            ("TOKENFOLD_ANALYTICS_ENABLED", "true"),
            ("TOKENFOLD_ANALYTICS_LEDGER_DB", ledger.to_str().unwrap()),
        ],
    );
    let result = &responses[0]["result"];
    assert_eq!(result["isError"], false, "{responses:?}");
    assert_eq!(
        result["structuredContent"],
        serde_json::json!({"kind": "code:rust"})
    );
    assert!(!result.to_string().contains("PRIVATE_FIXTURE"));
    assert_eq!(responses[1]["result"]["isError"], true);
    assert_eq!(responses[2]["result"]["isError"], true);
    assert!(!ledger.exists());
}

#[test]
fn tools_call_compress_returns_messages_array_and_report() {
    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "tokenfold_compress",
            "arguments": {
                "messages": [
                    {"role": "system", "content": "You are a helpful assistant."},
                    {"role": "user", "content": "hello"}
                ]
            }
        }
    });
    let responses = run_mcp(&format!("{request}\n"));
    assert_eq!(responses.len(), 1);
    let structured = &responses[0]["result"]["structuredContent"];
    assert!(structured["messages"].is_array());
    assert_eq!(structured["report"]["schema_version"], "2.2");
    let native = tokenfold_core::CompressionPolicy::builder()
        .representation(tokenfold_core::Representation::Json)
        .fidelity(tokenfold_core::Fidelity::Lossless)
        .build()
        .unwrap();
    assert_eq!(
        structured["report"]["feature_digest"],
        tokenfold_core::features::snapshot(&native).feature_digest
    );
    assert_eq!(responses[0]["result"]["isError"], false);
}

#[test]
fn shared_auto_mcp_routes_content_and_preserves_explicit_text() {
    let content = r#"{ "items": [1, 2] }"#;
    let mut requests = String::new();
    for (index, format) in [None, Some("auto"), Some("text")].into_iter().enumerate() {
        let mut arguments = serde_json::json!({"content": content});
        if let Some(format) = format {
            arguments["format"] = serde_json::json!(format);
        }
        let request = serde_json::json!({
            "jsonrpc": "2.0", "id": index + 1, "method": "tools/call",
            "params": {"name": "tokenfold_compress", "arguments": arguments},
        });
        requests.push_str(&format!("{request}\n"));
    }
    let responses = run_mcp(&requests);
    let results: Vec<_> = responses
        .iter()
        .map(|response| &response["result"]["structuredContent"])
        .collect();
    assert_eq!(results[0], results[1]);
    assert_eq!(results[0]["report"]["format"], "json");
    assert_eq!(results[2]["report"]["format"], "plain_text");
    assert_eq!(results[2]["content"], content);
}

#[test]
fn mcp_deadline_from_host_environment_keeps_the_last_safe_output() {
    let content = r#"{ "items": [1, 2] }"#;
    let request = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "tokenfold_compress", "arguments": {"content":content}},
    });
    let responses = run_mcp_with_env(
        &format!("{request}\n"),
        &[("TOKENFOLD_POLICY_DEADLINE_MS", "0")],
    );
    let value = &responses[0]["result"]["structuredContent"];
    assert_eq!(value["content"], content);
    assert_eq!(value["report"]["bypass"]["reason"], "deadline");
}

#[test]
fn named_savings_profile_defaults_mcp_target_without_pruning_lossless_calls() {
    let config = unique_temp_path("mcp_savings_profile").with_extension("toml");
    std::fs::write(
        &config,
        r#"
[policy]
savings_profile = "reviewed"
keep_ratio = 0.7
[policy.savings_profiles.reviewed]
quality_score = 0.97
cost = 0.1
approved_by = "reviewer"
target_tokens = 47
keep_ratio = 0.6
"#,
    )
    .unwrap();
    let request = |id, arguments| {
        serde_json::json!({
            "jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":"tokenfold_compress","arguments":arguments},
        })
    };
    let default = request(1, serde_json::json!({"content": r#"{"items":[1,2]}"#}));
    let explicit = request(
        2,
        serde_json::json!({"content": "ordinary text", "target_tokens":81}),
    );
    let reversible = |id, pruning| {
        let mut message = request(
            id,
            serde_json::json!({"content":r#"{"items":[1,2]}"#,"fidelity":"reversible","pruning":pruning}),
        );
        message["params"]["name"] = "tokenfold_inspect".into();
        message
    };
    let default_ratio = reversible(3, serde_json::json!({}));
    let same_ratio = reversible(4, serde_json::json!({"keep_ratio":0.7}));
    let explicit_ratio = reversible(5, serde_json::json!({"keep_ratio":0.8}));
    let replies = run_mcp_with_env(
        &format!("{default}\n{explicit}\n{default_ratio}\n{same_ratio}\n{explicit_ratio}\n"),
        &[
            ("TOKENFOLD_CONFIG", config.to_str().unwrap()),
            ("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "default"),
            ("TOKENFOLD_RETRIEVAL_BACKEND", "filesystem"),
        ],
    );
    std::fs::remove_file(config).unwrap();
    for (reply, expected) in replies.iter().zip([47, 81]) {
        let report = &reply["result"]["structuredContent"]["report"];
        assert_eq!(report["budget"]["target_tokens"], expected, "{reply}");
        assert_eq!(report["fidelity"], "lossless");
        assert!(report["pruning"].is_null());
    }
    let digest = |idx: usize| {
        let report = &replies[idx]["result"]["structuredContent"]["report"];
        assert_eq!(report["fidelity"], "reversible", "{}", replies[idx]);
        report["feature_digest"].as_str().unwrap()
    };
    assert_eq!(digest(2), digest(3));
    assert_ne!(digest(2), digest(4));
}

#[test]
fn toon_compression_mcp_rejects_growth_without_a_payload() {
    let request = serde_json::json!({
        "jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"tokenfold_compress","arguments":{
            "content":r#"{"x":[1,2]}"#,"format":"json","encoding":"toon"
        }},
    });
    let replies = run_mcp(&format!("{request}\n"));
    let result = &replies[0]["result"];
    assert_eq!(result["isError"], true);
    assert!(result["structuredContent"].is_null());
    assert!(
        result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("token count")
    );
}

#[test]
fn size_thresholds_apply_to_mcp_host_configuration() {
    let config = unique_temp_path("mcp_size_thresholds").with_extension("toml");
    std::fs::write(&config, "[policy]\nmin_unit_tokens = 10000\n").unwrap();
    let content = r#"{ "items": [1, 2] }"#;
    let request = serde_json::json!({
        "jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"tokenfold_compress","arguments":{"content":content}},
    });
    let replies = run_mcp_with_env(
        &format!("{request}\n"),
        &[("TOKENFOLD_CONFIG", config.to_str().unwrap())],
    );
    std::fs::remove_file(config).unwrap();
    assert_eq!(
        replies[0]["result"]["structuredContent"]["content"],
        content
    );
}

#[test]
fn local_provider_units_apply_host_role_policy_and_recount_mcp_output() {
    let config = unique_temp_path("mcp_role_units").with_extension("toml");
    std::fs::write(&config, "[policy]\ncompress_system = true\n").unwrap();
    let unit = serde_json::json!({"rows":(0..16).map(|id|
        serde_json::json!({"id":id,"status":"repetitive fixture keeps the provider envelope exact"})
    ).collect::<Vec<_>>()})
    .to_string();
    let request = serde_json::json!({
       "jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"tokenfold_compress","arguments":{
          "representation":"folded",
          "messages":[{"role":"system","content":unit},{"role":"user","content":"keep unchanged"}]
       }}
    });
    let result = run_mcp_with_env(
        &format!("{request}\n"),
        &[("TOKENFOLD_CONFIG", config.to_str().unwrap())],
    );
    std::fs::remove_file(config).unwrap();
    let result = &result[0]["result"]["structuredContent"];
    assert!(result["messages"][0]["content"].as_str().unwrap().len() < unit.len());
    assert_eq!(result["messages"][1]["content"], "keep unchanged");
    assert_eq!(result["report"]["units"][0]["role"], "system");
    let returned = serde_json::json!({"messages":result["messages"]});
    assert_eq!(
        result["report"]["compressed_tokens"].as_u64().unwrap() as usize,
        tokenfold_core::pipeline::configured_estimator()
            .count_bytes(returned.to_string().as_bytes())
    );
}

#[test]
fn mcp_data_stays_readable_unless_folded_is_requested() {
    let content = serde_json::json!((0..12).map(|id|
        serde_json::json!({"id":id,"display_status_for_queue":"repeated value kept inline"})
    ).collect::<Vec<_>>())
    .to_string();
    let tool = |id, arguments| {
        serde_json::json!({
            "jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":"tokenfold_compress","arguments":arguments}
        })
    };
    let plain = tool(1, serde_json::json!({"content":content}));
    let folded = tool(
        2,
        serde_json::json!({"content":content,"representation":"folded"}),
    );
    let invalid = tool(
        3,
        serde_json::json!({"content":content,"representation":false}),
    );
    let result = run_mcp(&format!("{plain}\n{folded}\n{invalid}\n"));
    assert_eq!(result[0]["result"]["structuredContent"]["content"], content);
    let candidate = result[1]["result"]["structuredContent"]["content"]
        .as_str()
        .unwrap();
    assert!(candidate.contains("__tf_cols__") && !candidate.contains("__tf_dict__"));
    assert_eq!(
        tokenfold_core::decode(candidate.as_bytes(), tokenfold_core::DecodeFormat::Json).unwrap(),
        content.as_bytes()
    );
    assert_eq!(result[2]["result"]["isError"], true);
}

#[test]
fn untrusted_fidelity_is_refused_by_mcp() {
    let body = serde_json::json!({
        "jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"tokenfold_compress","arguments":{
            "content":"{\"rows\":[0,1,2,3,4,5,6,7,8,9]}",
            "fidelity":"lossy","allow_unrecoverable":true,"target_tokens":2
        }}
    });
    let result = run_mcp(&format!("{body}\n"));
    let reply = &result[0]["result"];
    assert_eq!(reply["isError"], true);
    assert!(reply["structuredContent"].is_null());
}

#[test]
fn reversible_fidelity_rejects_malformed_mcp_pruning_constraints() {
    let requests = [
        serde_json::json!({"preserve_paths": "rows"}),
        serde_json::json!({"keep_ratio": "0.9"}),
        serde_json::json!({"retrieval_namespace": false}),
        serde_json::json!({"retrieval_store": ["other"]}),
    ]
    .into_iter()
    .enumerate()
    .map(|(id, pruning)| {
        serde_json::json!({
            "jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":"tokenfold_inspect","arguments":{
                "content":"{\"rows\":[0,1,2,3,4,5,6,7,8,9]}",
                "fidelity":"reversible","target_tokens":40,"pruning":pruning
            }}
        })
        .to_string()
    })
    .collect::<Vec<_>>()
    .join("\n");
    let replies = run_mcp(&format!("{requests}\n"));
    assert_eq!(replies.len(), 4);
    for reply in replies {
        assert_eq!(reply["result"]["isError"], true, "{reply}");
        assert!(reply["result"]["structuredContent"].is_null());
    }
}

#[test]
fn mcp_reserved_output_tokens_apply_to_a_complete_provider_envelope() {
    let config = unique_temp_path("mcp_reserved_output").with_extension("toml");
    std::fs::write(&config, "[policy]\nreserve_output_tokens = 127994\n").unwrap();
    let payload = serde_json::json!({"model":"gpt-4o","messages":[
        {"role":"system","content":"These system instructions must be preserved exactly."}
    ]})
    .to_string();
    let request = serde_json::json!({
        "jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"tokenfold_compress","arguments":{"content":payload}}
    });
    let results = run_mcp_with_env(
        &format!("{request}\n"),
        &[
            ("TOKENFOLD_CONFIG", config.to_str().unwrap()),
            (
                "TOKENFOLD_CONFIG_DIR",
                config.with_extension("missing").to_str().unwrap(),
            ),
        ],
    );
    std::fs::remove_file(config).unwrap();
    let result = &results[0]["result"]["structuredContent"];
    assert_eq!(result["content"], payload);
    assert_eq!(result["report"]["budget"]["target_tokens"], 6);
    assert_eq!(result["report"]["budget"]["status"], "unreachable");
}

#[test]
fn model_registry_errors_do_not_expose_host_configuration_to_mcp_clients() {
    let dir = unique_temp_path("mcp_model_registry");
    std::fs::create_dir(&dir).unwrap();
    let models = dir.join("models.toml");
    std::fs::write(&models, "[PRIVATE_TEST_FRAME\n").unwrap();
    let body = serde_json::json!({"model":"gpt-4o","messages":[{"role":"user","content":"hello"}]})
        .to_string();
    let request = serde_json::json!({
        "jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"tokenfold_inspect","arguments":{"content":body}}
    });
    let responses = run_mcp_with_env(
        &format!("{request}\n"),
        &[("TOKENFOLD_CONFIG_DIR", dir.to_str().unwrap())],
    );
    std::fs::remove_file(models).unwrap();
    std::fs::remove_dir(dir).unwrap();
    assert_eq!(responses[0]["result"]["isError"], true);
    assert_eq!(
        responses[0]["result"]["content"][0]["text"],
        "compression configuration unavailable"
    );
}

#[test]
fn mcp_compressor_controls_cannot_widen_host_policy() {
    let config = unique_temp_path("mcp_compressor_policy").with_extension("toml");
    std::fs::write(
        &config,
        "[compression]\ndisabled = [\"json_minify\", \"json_prune\"]\n",
    )
    .unwrap();
    let raw = r#"{ "items": [1, 2] }"#;
    let calls = [
        (
            "tokenfold_compress",
            serde_json::json!({
                "compressors":["json_minify","json_prune"],
                "pruning":{"keep_ratio":0.5},
            }),
        ),
        ("tokenfold_inspect", serde_json::json!({"disable":["typo"]})),
        (
            "tokenfold_compress",
            serde_json::json!({"compressors":"json_minify"}),
        ),
        (
            "tokenfold_compress",
            serde_json::json!({"disable":["secret_redaction"]}),
        ),
    ];
    let mut requests = String::new();
    for (i, (name, mut arguments)) in calls.into_iter().enumerate() {
        arguments["content"] = serde_json::json!(raw);
        requests.push_str(&format!(
            "{}\n",
            serde_json::json!({
                "jsonrpc":"2.0", "id":i+1, "method":"tools/call",
                "params":{"name":name, "arguments":arguments},
            })
        ));
    }
    let replies = run_mcp_with_env(
        &requests,
        &[
            ("TOKENFOLD_CONFIG", config.to_str().unwrap()),
            ("TOKENFOLD_RETRIEVAL_BACKEND", "memory"),
        ],
    );
    std::fs::remove_file(&config).unwrap();
    assert_eq!(replies[0]["result"]["structuredContent"]["content"], raw);
    for reply in &replies[1..] {
        assert_eq!(reply["result"]["isError"], true, "{reply}");
    }
}

#[test]
fn trusted_mcp_selection_matches_cli_feature_status() {
    let config = unique_temp_path("mcp_host_features").with_extension("toml");
    std::fs::write(
        &config,
        "[compression]\nexperimental = true\ntask_scope = \"code_review\"\nenable = [\"json_field_fold\"]\n",
    )
    .unwrap();
    let request = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {
            "name": "tokenfold_compress",
            "arguments": {"content": "{\"example\": 1}", "representation": "folded"}
        }
    });
    let replies = run_mcp_with_env(
        &format!("{request}\n"),
        &[("TOKENFOLD_CONFIG", config.to_str().unwrap())],
    );
    let status = Command::new(bin())
        .args([
            "features",
            "status",
            "--json",
            "--representation",
            "folded",
            "--config",
        ])
        .arg(&config)
        .output()
        .unwrap();
    std::fs::remove_file(&config).unwrap();
    assert!(status.status.success(), "{:?}", status.stderr);
    let snapshot: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(
        replies[0]["result"]["structuredContent"]["report"]["feature_digest"],
        snapshot["feature_digest"],
    );
}

#[test]
fn tools_call_inspect_never_returns_a_modified_payload() {
    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "tokenfold_inspect",
            "arguments": {"content": "hello world"}
        }
    });
    let responses = run_mcp(&format!("{request}\n"));
    let structured = &responses[0]["result"]["structuredContent"];
    assert!(structured.get("content").is_none());
    assert!(structured.get("messages").is_none());
    assert!(structured.get("preview").is_none());
    assert!(structured["report"]["schema_version"].is_string());
}

#[test]
fn tools_call_rejects_neither_content_nor_messages() {
    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": "tokenfold_compress", "arguments": {}}
    });
    let responses = run_mcp(&format!("{request}\n"));
    assert_eq!(responses[0]["result"]["isError"], true);
}

#[test]
fn tools_call_rejects_both_content_and_messages() {
    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "tokenfold_compress",
            "arguments": {"content": "a", "messages": []}
        }
    });
    let responses = run_mcp(&format!("{request}\n"));
    assert_eq!(responses[0]["result"]["isError"], true);
}

#[test]
fn unknown_tool_name_is_a_protocol_error_not_a_tool_error() {
    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": "not_a_real_tool", "arguments": {}}
    });
    let responses = run_mcp(&format!("{request}\n"));
    assert_eq!(responses[0]["error"]["code"], -32602);
}

#[test]
fn unknown_method_returns_jsonrpc_method_not_found() {
    let request = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "not/a/method"});
    let responses = run_mcp(&format!("{request}\n"));
    assert_eq!(responses[0]["error"]["code"], -32601);
}

#[test]
fn malformed_json_line_returns_parse_error_and_does_not_crash_the_server() {
    let requests = format!(
        "not json at all\n{}\n",
        serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})
    );
    let responses = run_mcp(&requests);
    assert_eq!(responses.len(), 2);
    assert_eq!(responses[0]["error"]["code"], -32700);
    assert_eq!(responses[1]["result"], serde_json::json!({}));
}

// ---- tokenfold_retrieve ----

#[test]
fn tools_call_retrieve_missing_hash_returns_missing_status_not_a_tool_error() {
    let store_path = unique_temp_path("retrieve_missing");
    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "tokenfold_retrieve",
            "arguments": {"hash": "0".repeat(64)}
        }
    });
    let responses = run_mcp_with_env(
        &format!("{request}\n"),
        &[(
            "TOKENFOLD_RETRIEVAL_STORE_PATH",
            store_path.to_str().unwrap(),
        )],
    );

    let structured = &responses[0]["result"]["structuredContent"];
    assert_eq!(structured["status"], "missing");
    assert_eq!(structured["source"], "local_mcp");
    assert_eq!(responses[0]["result"]["isError"], false);

    std::fs::remove_dir_all(&store_path).ok();
}

#[test]
fn tools_call_retrieve_explicit_namespace_overrides_json_marker_namespace() {
    let store_path = unique_temp_path("retrieve_namespace");
    let payload = b"stored in the explicit namespace";
    let store = tokenfold_core::retrieval_store::RetrievalStore::filesystem(&store_path);
    let stored = store.store(payload, "explicit", None).unwrap();
    let marker = serde_json::json!({
        "$tf_ref": {"hash": stored.hash, "alg": "sha256", "namespace": "embedded"}
    });
    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "tokenfold_retrieve",
            "arguments": {"marker": marker.to_string(), "namespace": "explicit"}
        }
    });
    let responses = run_mcp_with_env(
        &format!("{request}\n"),
        &[(
            "TOKENFOLD_RETRIEVAL_STORE_PATH",
            store_path.to_str().unwrap(),
        )],
    );
    assert_eq!(
        responses[0]["result"]["structuredContent"]["content"],
        String::from_utf8_lossy(payload).into_owned()
    );
    assert_eq!(
        responses[0]["result"]["structuredContent"]["strategies"],
        serde_json::json!([])
    );
    std::fs::remove_dir_all(&store_path).ok();
}

// ---- EP-05 Part B: authorized namespaces and bounded retrieval ----

#[test]
fn tools_call_retrieve_refuses_a_namespace_outside_the_authorized_set() {
    // A host granted one namespace must not be able to read another one it was not given, even
    // though the hash is real and sitting in the same store root.
    let store_path = unique_temp_path("retrieve_unauthorized");
    let store = tokenfold_core::retrieval_store::RetrievalStore::filesystem(&store_path);
    let stored = store
        .store(b"another tenant's data", "other", None)
        .unwrap();

    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "tokenfold_retrieve",
            "arguments": {"hash": stored.hash, "namespace": "other"}
        }
    });
    let responses = run_mcp_with_env(
        &format!("{request}\n"),
        &[
            (
                "TOKENFOLD_RETRIEVAL_STORE_PATH",
                store_path.to_str().unwrap(),
            ),
            ("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "mine"),
        ],
    );

    let structured = &responses[0]["result"]["structuredContent"];
    assert_eq!(structured["status"], "unauthorized");
    // A refusal must not be a tool error -- the call succeeded and was correctly denied.
    assert_eq!(responses[0]["result"]["isError"], false);
    assert!(
        structured.get("content").is_none(),
        "an unauthorized retrieval must not leak content: {structured}"
    );
    std::fs::remove_dir_all(&store_path).ok();
}

#[test]
fn tools_call_retrieve_unauthorized_does_not_reveal_whether_the_hash_exists() {
    // Both an existing hash and an absent one must answer identically, otherwise the status
    // field becomes an existence oracle for namespaces the caller cannot read.
    let store_path = unique_temp_path("retrieve_no_oracle");
    let store = tokenfold_core::retrieval_store::RetrievalStore::filesystem(&store_path);
    let stored = store.store(b"private", "other", None).unwrap();

    let run_one = |hash: &str| {
        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "tokenfold_retrieve",
                "arguments": {"hash": hash, "namespace": "other"}
            }
        });
        run_mcp_with_env(
            &format!("{request}\n"),
            &[
                (
                    "TOKENFOLD_RETRIEVAL_STORE_PATH",
                    store_path.to_str().unwrap(),
                ),
                ("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "mine"),
            ],
        )[0]["result"]["structuredContent"]
            .clone()
    };

    assert_eq!(run_one(&stored.hash), run_one(&"a".repeat(64)));
    std::fs::remove_dir_all(&store_path).ok();
}

#[test]
fn tools_call_retrieve_still_serves_an_authorized_namespace() {
    // Restricting the set must not break the namespaces that were actually granted.
    let store_path = unique_temp_path("retrieve_authorized_ok");
    let payload = b"my own recoverable original";
    let store = tokenfold_core::retrieval_store::RetrievalStore::filesystem(&store_path);
    let strategy = tokenfold_core::retrieval_store::RetrievalStrategy::new("json_prune", "1.0.0");
    let stored = store
        .store_batch_with_strategy_until(
            &[(payload.as_slice(), "mine", None)],
            None,
            Some(&strategy),
            || false,
        )
        .unwrap()
        .unwrap()
        .pop()
        .unwrap();

    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "tokenfold_retrieve",
            "arguments": {"hash": stored.hash, "namespace": "mine"}
        }
    });
    let responses = run_mcp_with_env(
        &format!("{request}\n"),
        &[
            (
                "TOKENFOLD_RETRIEVAL_STORE_PATH",
                store_path.to_str().unwrap(),
            ),
            ("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "mine,spare"),
        ],
    );
    let response = &responses[0]["result"]["structuredContent"];
    assert_eq!(
        response["content"],
        String::from_utf8_lossy(payload).into_owned()
    );
    assert_eq!(response["strategies"], serde_json::json!([strategy]));
    std::fs::remove_dir_all(&store_path).ok();
}

#[test]
fn tools_call_retrieve_refuses_an_oversized_restore_and_never_truncates() {
    // Bounded retrieval refuses rather than returning a prefix: a truncated JSON row handed back
    // as the original would silently corrupt the recovered context.
    let store_path = unique_temp_path("retrieve_over_budget");
    let payload = b"{\"row\":1,\"payload\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaa\"}";
    let store = tokenfold_core::retrieval_store::RetrievalStore::filesystem(&store_path);
    let stored = store.store(payload, "default", None).unwrap();

    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": "tokenfold_retrieve", "arguments": {"hash": stored.hash}}
    });
    let responses = run_mcp_with_env(
        &format!("{request}\n"),
        &[
            (
                "TOKENFOLD_RETRIEVAL_STORE_PATH",
                store_path.to_str().unwrap(),
            ),
            ("TOKENFOLD_RETRIEVAL_MAX_RESTORE_BYTES", "10"),
        ],
    );

    let structured = &responses[0]["result"]["structuredContent"];
    assert_eq!(structured["status"], "over_budget");
    assert_eq!(structured["bytes"], payload.len());
    assert_eq!(structured["limit_bytes"], 10);
    assert!(
        structured.get("content").is_none(),
        "an over-budget retrieval must return no partial content: {structured}"
    );
    std::fs::remove_dir_all(&store_path).ok();
}

#[test]
fn tools_call_retrieve_is_unrestricted_when_no_authorization_is_configured() {
    // Backward compatibility: an existing host that configures nothing keeps the pre-EP-05
    // behavior rather than being locked out of its own store.
    let store_path = unique_temp_path("retrieve_unrestricted");
    let payload = b"legacy unrestricted retrieval";
    let store = tokenfold_core::retrieval_store::RetrievalStore::filesystem(&store_path);
    let stored = store.store(payload, "anything", None).unwrap();

    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "tokenfold_retrieve",
            "arguments": {"hash": stored.hash, "namespace": "anything"}
        }
    });
    let responses = run_mcp_with_env(
        &format!("{request}\n"),
        &[(
            "TOKENFOLD_RETRIEVAL_STORE_PATH",
            store_path.to_str().unwrap(),
        )],
    );
    assert_eq!(
        responses[0]["result"]["structuredContent"]["content"],
        String::from_utf8_lossy(payload).into_owned()
    );
    std::fs::remove_dir_all(&store_path).ok();
}

#[test]
fn tools_call_retrieve_requires_at_least_one_reference() {
    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": "tokenfold_retrieve", "arguments": {}}
    });
    let responses = run_mcp(&format!("{request}\n"));
    assert_eq!(responses[0]["result"]["isError"], true);
}

// ---- tokenfold_stats ----

#[test]
fn tools_call_stats_aggregates_the_local_ledger_and_carries_no_raw_payload() {
    let ledger_path = unique_temp_path("stats_ledger").with_extension("db");
    let record = tokenfold_core::stats::LedgerRecord {
        request_id: "tc-mcptest1".to_string(),
        timestamp: "2026-01-01T00:00:00Z".to_string(),
        surface: "cli".to_string(),
        format: "plain_text".to_string(),
        preset: "balanced".to_string(),
        status: "compressed".to_string(),
        original_tokens: 1000,
        compressed_tokens: 600,
        saved_tokens: 400,
        savings_pct: 40.0,
        bypass_reason: None,
        project_hash: None,
        ..Default::default()
    };
    tokenfold_core::stats::LedgerStore::new(&ledger_path)
        .append(&record)
        .unwrap();

    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": "tokenfold_stats", "arguments": {"scope": "project"}}
    });
    let responses = run_mcp_with_env(
        &format!("{request}\n"),
        &[
            ("TOKENFOLD_ANALYTICS_ENABLED", "true"),
            (
                "TOKENFOLD_ANALYTICS_LEDGER_DB",
                ledger_path.to_str().unwrap(),
            ),
        ],
    );

    let structured = &responses[0]["result"]["structuredContent"];
    assert_eq!(structured["schema_version"], "1.0");
    assert_eq!(structured["scope"], "project");
    assert_eq!(structured["requests"], 1);
    assert_eq!(structured["raw_tokens"], 1000);
    assert_eq!(structured["compressed_tokens"], 600);
    assert!(structured.get("recent_requests").is_some());

    std::fs::remove_file(&ledger_path).ok();
}

#[test]
fn mcp_stats_groups_private_session_and_agent_labels_within_the_window() {
    use tokenfold_core::{measurement::opaque_id, stats};
    let ledger = unique_temp_path("stats_groups").with_extension("db");
    let store = stats::LedgerStore::new(&ledger);
    store
        .append(&stats::LedgerRecord {
            timestamp: stats::format_unix_timestamp(stats::now_unix() - 86_400),
            request_id: "old-request".into(),
            ..Default::default()
        })
        .unwrap();
    let call = |id, name: &str, arguments| json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":arguments}});
    let first =
        json!({"content":"sample", "session_id":"private-session", "agent_label":"private-first"});
    let requests = [
        call(1, "tokenfold_compress", first.clone()),
        call(
            2,
            "tokenfold_compress",
            json!({"content":"other", "session_id":"private-session", "agent_label":"private-second"}),
        ),
        call(3, "tokenfold_inspect", first),
        call(
            4,
            "tokenfold_stats",
            json!({"group_by":"session", "window":"1h"}),
        ),
        call(
            5,
            "tokenfold_stats",
            json!({"group_by":"agent", "window":"1h"}),
        ),
        call(
            6,
            "tokenfold_stats",
            json!({"group_by":"session_agent", "window":"1h"}),
        ),
    ];
    let responses = run_mcp_with_env(
        &requests.map(|r| format!("{r}\n")).concat(),
        &[
            ("TOKENFOLD_ANALYTICS_ENABLED", "true"),
            ("TOKENFOLD_ANALYTICS_LEDGER_DB", ledger.to_str().unwrap()),
        ],
    );
    assert_eq!(responses.len(), 6);
    for response in &responses {
        assert_eq!(response["result"]["isError"], false);
        assert!(!response.to_string().contains("private-"));
    }
    let session = opaque_id("private-session");
    let agent = opaque_id("private-first");
    let rows = store.read_all().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[1].session_id.as_ref(), Some(&session));
    assert_eq!(rows[1].agent_label.as_ref(), Some(&agent));
    assert!(
        !std::fs::read_to_string(&ledger)
            .unwrap()
            .contains("private-")
    );
    let groups = |i: usize| {
        let value = &responses[i]["result"]["structuredContent"];
        assert_eq!(value.as_object().unwrap().len(), 1);
        value["groups"].as_array().unwrap()
    };
    assert_eq!(groups(3).len(), 1);
    assert_eq!(groups(3)[0]["label"], session);
    assert_eq!(groups(3)[0]["requests"], 2);
    assert_eq!(groups(4).len(), 2);
    assert!(groups(4).iter().any(|g| g["label"] == agent));
    assert_eq!(groups(5).len(), 2);
    let pair = format!("{session}:{agent}");
    assert!(
        groups(5)
            .iter()
            .any(|g| g["label"] == pair && g["requests"] == 1)
    );
    for path in [ledger.with_extension("db.lock"), ledger] {
        std::fs::remove_file(path).ok();
    }
}

#[test]
fn mcp_rejects_invalid_attribution_without_echoing_labels() {
    let mut requests = String::new();
    for (id, (name, mut args)) in [
        ("tokenfold_compress", json!({"session_id":"   "})),
        ("tokenfold_compress", json!({"session_id":42})),
        (
            "tokenfold_compress",
            json!({"agent_label":"private-\nagent"}),
        ),
        ("tokenfold_compress", json!({"agent_label":"é".repeat(65)})),
        ("tokenfold_stats", json!({"group_by":"private-invalid"})),
        (
            "tokenfold_stats",
            json!({"group_by":"agent", "scope":"project"}),
        ),
        (
            "tokenfold_stats",
            json!({"group_by":"session", "window":false}),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        if name == "tokenfold_compress" {
            args["content"] = json!("sample");
        }
        let request = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":args}});
        requests.push_str(&format!("{request}\n"));
    }
    let responses = run_mcp(&requests);
    assert_eq!(responses.len(), 7);
    for response in responses {
        assert_eq!(response["result"]["isError"], true);
        assert!(!response.to_string().contains("private-"));
    }
}

#[test]
fn tools_call_stats_rejects_unknown_scope() {
    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": "tokenfold_stats", "arguments": {"scope": "nonsense"}}
    });
    let responses = run_mcp(&format!("{request}\n"));
    assert_eq!(responses[0]["result"]["isError"], true);
}

#[test]
fn mcp_uses_host_analytics_config_and_counts_each_compress_call_not_inspect() {
    let config = unique_temp_path("analytics_config").with_extension("toml");
    let ledger = config.with_extension("db");
    let project = unique_temp_path("analytics_project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(
        &config,
        format!(
            "[analytics]\nenabled = true\nledger_db = '{}'\n",
            ledger.file_name().unwrap().to_str().unwrap()
        ),
    )
    .unwrap();
    let requests = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"tokenfold_compress\",\"arguments\":{\"content\":\"sample text\"}}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"tokenfold_inspect\",\"arguments\":{\"content\":\"preview only\"}}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"tokenfold_compress\",\"arguments\":{\"content\":\"private rejected input\",\"encoding\":\"private-unknown-encoding\"}}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/call\",\"params\":{\"name\":\"tokenfold_inspect\",\"arguments\":{}}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"tools/call\",\"params\":{\"name\":\"tokenfold_stats\",\"arguments\":{}}}\n",
    );
    let response = run_mcp_in_dir(
        requests,
        &[
            ("TOKENFOLD_CONFIG", config.to_str().unwrap()),
            ("TOKENFOLD_ANALYTICS_ENABLED", ""),
        ],
        Some(&project),
        &[],
    );
    assert_eq!(response[2]["result"]["isError"], true);
    assert_eq!(response[3]["result"]["isError"], true);
    let stats = &response[4]["result"]["structuredContent"];
    assert_eq!(stats["requests"], 2);
    let rows = stats["recent_requests"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row["surface"] == "mcp"));
    let error = rows.iter().find(|row| row["status"] == "error").unwrap();
    assert_eq!(error["original_tokens"], 0);
    assert_eq!(error["compressed_tokens"], 0);
    assert_eq!(error["saved_tokens"], 0);
    assert!(error.get("estimator_is_exact").is_none());
    let disabled = run_mcp_with_env(requests, &[("TOKENFOLD_CONFIG", config.to_str().unwrap())]);
    assert_eq!(disabled[4]["result"]["structuredContent"]["requests"], 0);
    let persisted = std::fs::read_to_string(&ledger).unwrap();
    assert_eq!(persisted.lines().count(), 2);
    for private in [
        "sample text",
        "preview only",
        "private rejected input",
        "private-unknown-encoding",
    ] {
        assert!(!persisted.contains(private));
    }
    assert!(!project.join(ledger.file_name().unwrap()).exists());

    for path in [config, ledger.with_extension("db.lock"), ledger] {
        let _ = std::fs::remove_file(path);
    }
    std::fs::remove_dir(project).unwrap();
}

#[test]
fn mcp_does_not_discover_worktree_local_ledger_config() {
    let root = unique_temp_path("project_analytics");
    std::fs::create_dir(&root).unwrap();
    let config = root.join("tokenfold.toml");
    std::fs::write(&config, "[analytics]\nledger_db = 'untrusted.db'\n").unwrap();
    let dir = root.to_str().unwrap();
    let request = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"tokenfold_compress\",\"arguments\":{\"content\":\"sample\"}}}\n";
    let responses = run_mcp_in_dir(
        request,
        &[
            ("TOKENFOLD_ANALYTICS_ENABLED", "true"),
            ("HOME", dir),
            ("XDG_CONFIG_HOME", dir),
            ("XDG_DATA_HOME", dir),
        ],
        Some(&root),
        &[],
    );
    assert_eq!(responses[0]["result"]["isError"], false);
    assert!(!root.join("untrusted.db").exists());
    let ledger = root.join("tokenfold/ledger.db");
    assert_eq!(std::fs::read_to_string(&ledger).unwrap().lines().count(), 1);
    for path in [config, ledger.with_extension("db.lock"), ledger] {
        std::fs::remove_file(path).unwrap();
    }
    std::fs::remove_dir(root.join("tokenfold")).unwrap();
    std::fs::remove_dir(root).unwrap();
}
