//! Black-box tests against the compiled `tokenfold` binary, covering the v0.1 CLI contract:
//! stream routing, exit codes, `--disable secret_redaction` rejection, and
//! stdin handling.

use std::io::Write;
use std::process::{Command, Stdio};

#[path = "../../../tests/fixtures/sdk-prepare/provider_prose.rs"]
mod provider_prose;

/// Every test spawns the real `tokenfold` binary as a child process, and a plain
/// `compress`/`wrap` run appends to the local analytics ledger by default
/// (`[analytics].enabled = true`). Without this, every test in this file would silently write a
/// real `ledger.db` under the *developer's actual home directory* (`$XDG_DATA_HOME` /
/// `~/.local/share/tokenfold`) on every run. Redirecting `XDG_DATA_HOME` once, for the whole
/// test binary's lifetime, keeps every child process's default ledger (and retrieval store)
/// path inside a throwaway temp directory instead — this only overrides the *parent* test
/// process's own env (inherited by children at spawn time), never the developer's real one.
fn bin() -> &'static str {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let dir = std::env::temp_dir().join(format!(
            "tokenfold_cli_test_xdg_data_home_{}",
            std::process::id()
        ));
        unsafe {
            std::env::set_var("XDG_DATA_HOME", dir);
        }
    });
    env!("CARGO_BIN_EXE_tokenfold")
}

fn payload_path() -> String {
    concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../examples/openai_payload.json"
    )
    .to_string()
}

#[test]
fn launch_lists_routes_without_discovering_agents_or_config() {
    let root = unique_temp_dir("launch_list");
    let output = Command::new(bin())
        .args(["launch", "--list"])
        .env("PATH", root.join("no-binaries"))
        .env("TOKENFOLD_PORT", "ignored-by-list")
        .env("TOKENFOLD_DATA_DIR", root.join("data"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output);
    let list: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 16);
    for (index, name, routing, version, upstream) in [
        (13, "grok", "env", "1.0.112", "https://api.x.ai"),
        (14, "droid", "file", "1.33.0", "https://api.openai.com"),
        (15, "hermes", "file", "0.19.0", "https://api.openai.com"),
    ] {
        assert_eq!(list[index]["agent"], name);
        assert_eq!(list[index]["routing"], routing);
        assert_eq!(list[index]["recorded_version"], version);
        assert_eq!(list[index]["upstream"], upstream);
    }
    for (index, name) in [(11, "claude-foundry"), (12, "claude-vertex")] {
        assert_eq!(list[index]["agent"], name);
        assert_eq!(list[index]["routing"], "env");
        assert_eq!(list[index]["recorded_version"], "2.1.337");
    }
    assert_eq!(list[10]["agent"], "copilot");
    assert_eq!(list[10]["routing"], "env");
    assert_eq!(list[10]["upstream"], "https://api.openai.com");
    assert_eq!(list[10]["recorded_version"], "1.0.110");
    assert_eq!(list[0]["agent"], "claude");
    assert_eq!(list[0]["routing"], "env");
    assert_eq!(list[0]["upstream"], "https://api.anthropic.com");
    assert_eq!(list[1]["agent"], "codex");
    assert_eq!(list[1]["routing"], "argv");
    assert_eq!(list[1]["upstream"], "https://api.openai.com");
    assert_eq!(list[2]["agent"], "opencode");
    assert_eq!(list[2]["routing"], "env");
    assert_eq!(list[2]["upstream"], "https://api.openai.com");
    assert_eq!(list[3]["agent"], "gemini");
    assert_eq!(list[3]["routing"], "env");
    assert_eq!(
        list[3]["upstream"],
        "https://generativelanguage.googleapis.com"
    );
    for (target, (name, _)) in list.as_array().unwrap()[4..].iter().zip(ROUTED_AGENTS) {
        assert_eq!(target["agent"], name);
        assert_eq!(
            target["routing"],
            if name == "omp" { "file" } else { "env" }
        );
        assert_eq!(target["upstream"], agent_origin(name));
    }
    assert!(!root.exists());
}

#[test]
fn manual_setup_is_print_only_and_separate_from_runnable_agents() {
    let root = unique_temp_dir("manual_setup");
    let run = |args: &[&str]| {
        Command::new(bin())
            .arg("launch")
            .args(args)
            .env("PATH", root.join("missing"))
            .env("TOKENFOLD_DATA_DIR", &root)
            .env("TOKENFOLD_PORT", "invalid")
            .env("TOKENFOLD_CONFIG", root.join("missing.toml"))
            .output()
            .unwrap()
    };
    for (host, field) in [
        ("cursor", "Base URL override"),
        ("zcode", "Chat Completions"),
        ("cline", "OpenAI Compatible"),
        ("continue", "apiBase"),
        ("antigravity", "GOOGLE_GEMINI_BASE_URL"),
    ] {
        let out = run(&["--print-setup", host]);
        assert!(out.status.success(), "{out:?}");
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["agent"], host);
        assert_eq!(v["routing"], "print-only");
        assert!(v["setup"].as_str().unwrap().contains(field));
        let (url, upstream) = if host == "antigravity" {
            (
                "http://127.0.0.1:8787",
                "https://generativelanguage.googleapis.com",
            )
        } else {
            ("http://127.0.0.1:8787/v1", "https://api.openai.com")
        };
        assert_eq!(v["base_url"], url);
        assert_eq!(
            v["proxy"],
            serde_json::json!([
                "tokenfold-proxy",
                "--bind",
                "127.0.0.1:8787",
                "--upstream",
                upstream
            ])
        );
        assert!(!run(&[host]).status.success());
    }
    for conflict in ["--list", "claude", "--dry-run", "--stateless"] {
        assert!(!run(&["--print-setup", "cursor", conflict]).status.success());
    }
    assert!(!root.exists());
}

const QUIET_ENV_EXPECTED: [(&str, &str); 6] = [
    ("NO_COLOR", "1"),
    ("PAGER", "cat"),
    ("GIT_PAGER", "cat"),
    ("CARGO_TERM_PROGRESS_WHEN", "never"),
    ("NPM_CONFIG_PROGRESS", "false"),
    ("PIP_PROGRESS_BAR", "off"),
];

#[test]
fn launch_wire_debug_is_explicit_and_only_for_owned_stateful_proxies() {
    let root = unique_temp_dir("launch_wire_debug");
    let run = |args: &[&str]| {
        let mut command = Command::new(bin());
        clear_gemini_env(&mut command);
        command
            .args(["launch", "--wire-debug"])
            .arg(&root)
            .args(args)
            .env("TOKENFOLD_PORT", "0")
            .output()
            .unwrap()
    };
    let preview = run(&["claude", "--dry-run", "--mcp"]);
    assert!(preview.status.success(), "{preview:?}");
    let json: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(json["wire_debug"], true);
    assert!(!json.to_string().contains("launch_wire_debug"));
    assert!(!root.exists());
    for args in [
        &["codex", "--dry-run"][..],
        &["opencode", "--dry-run"],
        &["gemini", "--dry-run"],
        &["claude", "--dry-run", "--stateless"],
        &["claude", "--dry-run", "--service-profile", "claude"],
        &["--list"],
        &["--print-setup", "cursor"],
    ] {
        let denied = run(args);
        assert!(!denied.status.success(), "{args:?}");
        assert!(String::from_utf8_lossy(&denied.stderr).contains("--wire-debug"));
    }
}

#[test]
fn launch_quiet_env_previews_exact_child_values_for_all_routes() {
    let root = unique_temp_dir("launch_quiet_preview");
    for agent in [
        "claude",
        "codex",
        "opencode",
        "gemini",
        "aider",
        "goose",
        "openhands",
        "kimi",
        "vibe",
        "omp",
        "copilot",
        "claude-foundry",
        "claude-vertex",
        "grok",
        "droid",
        "hermes",
    ] {
        let mut command = Command::new(bin());
        clear_gemini_env(&mut command);
        if matches!(agent, "claude-foundry" | "claude-vertex") {
            claude_cloud_env(&mut command, agent);
        }
        command
            .args(["launch", agent, "--dry-run"])
            .env("PATH", root.join("no-binaries"))
            .env("PAGER", "private parent pager")
            .env("TOKENFOLD_DATA_DIR", root.join("data"))
            .env_remove("TOKENFOLD_PORT");
        let default = command.output().unwrap();
        assert!(default.status.success(), "{agent}: {default:?}");
        let default: serde_json::Value = serde_json::from_slice(&default.stdout).unwrap();
        assert!(
            QUIET_ENV_EXPECTED
                .iter()
                .all(|(name, _)| default["env"].get(name).is_none())
        );
        let mut expected = default["env"].clone();
        for (name, value) in QUIET_ENV_EXPECTED {
            expected[name] = serde_json::json!(value);
        }
        let quiet = command.arg("--quiet-env").output().unwrap();
        assert!(quiet.status.success(), "{agent}: {quiet:?}");
        let quiet: serde_json::Value = serde_json::from_slice(&quiet.stdout).unwrap();
        assert_eq!(quiet["env"], expected, "{agent}");
        assert_eq!(quiet["argv"], default["argv"], "{agent}");
        assert_eq!(quiet["files"], default["files"], "{agent}");
    }
    let list = Command::new(bin())
        .args(["launch", "--list", "--quiet-env"])
        .output()
        .unwrap();
    assert_eq!(list.status.code(), Some(2));
    assert!(list.stdout.is_empty());
    assert!(String::from_utf8_lossy(&list.stderr).contains("cannot be used with"));
    assert!(!root.exists());
}

#[test]
fn launch_mcp_previews_only_session_registration_without_tokens_or_files() {
    let root = unique_temp_dir("launch_mcp");
    for agent in ["claude", "codex"] {
        let mut command = Command::new(bin());
        command
            .args(["launch", agent, "--dry-run", "--mcp"])
            .env("TOKENFOLD_PORT", "12345")
            .env("TOKENFOLD_DATA_DIR", root.join("data"))
            .env("CODEX_HOME", root.join("home"))
            .env("TOKENFOLD_PROXY_TOKEN", "private-proxy-canary")
            .env("TOKENFOLD_LAUNCH_MCP_TOKEN", "private-launch-canary");
        if agent == "codex" {
            command.args(["--", "exec", "--json"]);
        }
        let out = command.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        for bytes in [&out.stdout, &out.stderr] {
            assert!(!String::from_utf8_lossy(bytes).contains("private-"));
        }
        let plan: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(plan["files"], serde_json::json!([]));
        let argv = &plan["argv"];
        if agent == "claude" {
            assert_eq!(argv[0], "--mcp-config");
            let config: serde_json::Value =
                serde_json::from_str(argv[1].as_str().unwrap()).unwrap();
            let server = &config["mcpServers"]["tokenfold"];
            assert_eq!(server["url"], "http://127.0.0.1:12345/mcp");
            assert_eq!(
                server["headers"]["X-TokenFold-Proxy-Token"],
                "${TOKENFOLD_LAUNCH_MCP_TOKEN}"
            );
        } else {
            assert_eq!(argv[0], "exec");
            assert_eq!(argv[7], "-c");
            assert_eq!(argv[8], r#"cli_auth_credentials_store="ephemeral""#);
            assert_eq!(argv[5], "-c");
            assert_eq!(
                argv[6],
                r#"mcp_servers.tokenfold={url="http://127.0.0.1:12345/mcp",env_http_headers={X-TokenFold-Proxy-Token="TOKENFOLD_LAUNCH_MCP_TOKEN"}}"#
            );
        }
    }
    for args in [
        &["--service-profile", "claude"][..],
        &["--", "--mcp-config", "{}"],
        &["--", "--mcp-config={}"],
    ] {
        let out = Command::new(bin())
            .args(["launch", "claude", "--dry-run", "--mcp"])
            .args(args)
            .env_remove("TOKENFOLD_PORT")
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("--mcp"));
    }
    assert!(!root.exists());
}

fn claude_cloud_env(command: &mut Command, agent: &str) {
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy().to_ascii_uppercase();
        if name.starts_with("ANTHROPIC_") || name.starts_with("CLAUDE_CODE_") {
            command.env_remove(key);
        }
    }
    if agent == "claude-foundry" {
        command
            .env("ANTHROPIC_FOUNDRY_RESOURCE", "example-resource")
            .env("ANTHROPIC_FOUNDRY_API_KEY", "private credential");
    } else {
        command
            .env("ANTHROPIC_VERTEX_PROJECT_ID", "example-project")
            .env("CLOUD_ML_REGION", "us-east5")
            .env("GOOGLE_APPLICATION_CREDENTIALS", "private adc path");
    }
}

#[test]
fn launch_claude_cloud_pins_provider_paths_without_credentials_or_overrides() {
    let root = unique_temp_dir("launch_claude_cloud");
    let preview = |agent: &str, options: &[&str], overrides: &[(&str, &str)]| {
        let mut command = Command::new(bin());
        claude_cloud_env(&mut command, agent);
        let output = command
            .args(["launch", agent, "--dry-run"])
            .args(options)
            .env("TOKENFOLD_PORT", "8791")
            .env("TOKENFOLD_DATA_DIR", root.join("data"))
            .env("PATH", root.join("no-binaries"))
            .envs(overrides.iter().copied())
            .output()
            .unwrap();
        for bytes in [&output.stdout, &output.stderr] {
            assert!(!String::from_utf8_lossy(bytes).contains("private "));
        }
        output
    };
    for (agent, backend, upstream, suffix, conflicting) in [
        (
            "claude-foundry",
            "FOUNDRY",
            "https://example-resource.services.ai.azure.com",
            "/anthropic",
            "CLAUDE_CODE_USE_VERTEX",
        ),
        (
            "claude-vertex",
            "VERTEX",
            "https://us-east5-aiplatform.googleapis.com",
            "/v1",
            "CLAUDE_CODE_USE_FOUNDRY",
        ),
    ] {
        let out = preview(agent, &[], &[]);
        assert!(out.status.success(), "{agent}: {out:?}");
        let plan: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(plan["agent"], agent);
        assert_eq!(plan["upstream"], upstream);
        assert_eq!(plan["stateless"], true);
        assert_eq!(plan["files"], serde_json::json!([]));
        let env = &plan["env"];
        let base = format!("ANTHROPIC_{backend}_BASE_URL");
        assert_eq!(env[&base], format!("http://127.0.0.1:8791{suffix}"));
        assert_eq!(env[format!("CLAUDE_CODE_USE_{backend}")], "1");
        assert!(env.get("ANTHROPIC_BASE_URL").is_none());
        for args in [
            &["--mcp"][..],
            &["--project-settings"],
            &["--upstream", "https://elsewhere.invalid"],
        ] {
            let denied = preview(agent, args, &[]);
            assert!(
                !denied.status.success() && denied.stdout.is_empty(),
                "{agent}: {args:?}"
            );
        }
        for pair in [
            (base.as_str(), "https://stale.invalid"),
            (conflicting, "1"),
            ("CLAUDE_CODE_USE_BEDROCK", "1"),
        ] {
            let denied = preview(agent, &[], &[pair]);
            assert!(
                !denied.status.success() && denied.stdout.is_empty(),
                "{agent}: {pair:?}"
            );
        }
    }
    for (agent, key, invalid) in [
        (
            "claude-foundry",
            "ANTHROPIC_FOUNDRY_RESOURCE",
            "example.invalid",
        ),
        ("claude-foundry", "ANTHROPIC_FOUNDRY_RESOURCE", "user@other"),
        (
            "claude-vertex",
            "ANTHROPIC_VERTEX_PROJECT_ID",
            "example/other",
        ),
        ("claude-vertex", "CLOUD_ML_REGION", "us-east5.invalid"),
    ] {
        for value in ["", invalid] {
            let denied = preview(agent, &[], &[(key, value)]);
            assert!(
                !denied.status.success() && denied.stdout.is_empty(),
                "{agent}: {key}={value}"
            );
        }
    }
    assert!(!root.exists());
}

#[test]
fn launch_claude_previews_managed_args_without_echoing_child_args_or_secrets() {
    let root = unique_temp_dir("launch_claude");
    let mut command = Command::new(bin());
    command
        .args([
            "launch",
            "claude",
            "--dry-run",
            "--1m",
            "--tool-search",
            "auto:0",
            "--",
            "--model=sonnet[1m][1M]",
            "--print",
            "private prompt contents",
        ])
        .env("PATH", root.join("no-binaries"))
        .env("TOKENFOLD_DATA_DIR", root.join("data"))
        .env("ANTHROPIC_API_KEY", "private credential canary")
        .env_remove("TOKENFOLD_PORT")
        .env_remove("ENABLE_TOOL_SEARCH");
    let output = command.output().unwrap();
    assert!(output.status.success(), "{:?}", output);
    let plan: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(plan["routing"], "env");
    assert_eq!(plan["client_usage"], "uncompressed");
    assert_eq!(
        plan["env"],
        serde_json::json!({"ANTHROPIC_BASE_URL": "http://127.0.0.1:0", "ENABLE_TOOL_SEARCH": "auto:0"})
    );
    assert_eq!(plan["argv"], serde_json::json!(["--model", "sonnet[1m]"]));
    assert_eq!(plan["forwarded_arg_count"], 2);
    assert_eq!(plan["files"], serde_json::json!([]));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("private "));

    let inherited = command
        .env("ENABLE_TOOL_SEARCH", "private parent setting")
        .output()
        .unwrap();
    assert!(inherited.status.success(), "{:?}", inherited);
    let plan: serde_json::Value = serde_json::from_slice(&inherited.stdout).unwrap();
    assert_eq!(
        plan["env"],
        serde_json::json!({"ANTHROPIC_BASE_URL": "http://127.0.0.1:0"})
    );
    assert!(!String::from_utf8_lossy(&inherited.stdout).contains("private "));
    assert!(!root.exists());
}

#[test]
fn launch_project_settings_previews_only_the_claude_file_without_writing() {
    let root = unique_temp_dir("project_preview");
    std::fs::create_dir(&root).unwrap();
    let preview = |agent: &str, extra: &[&str]| {
        Command::new(bin())
            .current_dir(&root)
            .args(["launch", agent, "--project-settings", "--dry-run"])
            .args(extra)
            .env("TOKENFOLD_DATA_DIR", root.join("data"))
            .env_remove("TOKENFOLD_PORT")
            .env_remove("CLAUDE_CODE_SIMPLE")
            .env_remove("ANTHROPIC_BASE_URL")
            .output()
            .unwrap()
    };
    let output = preview("claude", &[]);
    assert!(output.status.success(), "{output:?}");
    let plan: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(plan["routing"], "file");
    assert_eq!(
        plan["files"],
        serde_json::json!([".claude/settings.local.json"])
    );
    assert!(plan["env"].get("ANTHROPIC_BASE_URL").is_none());
    assert!(!preview("codex", &[]).status.success());
    for flag in [
        "--settings=private",
        "--setting-sources",
        "--bare",
        "--worktree",
        "-w",
        "--remote",
        "--cwd",
    ] {
        let denied = preview("claude", &["--", flag]);
        assert!(!denied.status.success(), "{flag}: {denied:?}");
    }
    std::fs::remove_dir(root).unwrap();
}

fn clear_gemini_env(command: &mut Command) {
    for key in [
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
        "GOOGLE_GENAI_USE_VERTEXAI",
        "GOOGLE_CLOUD_LOCATION",
        "GOOGLE_CLOUD_PROJECT",
        "GOOGLE_CLOUD_PROJECT_ID",
        "GOOGLE_GENAI_USE_GCA",
        "GEMINI_CLI_USE_COMPUTE_ADC",
        "CLOUD_SHELL",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "GOOGLE_GEMINI_BASE_URL",
        "GOOGLE_VERTEX_BASE_URL",
    ] {
        command.env_remove(key);
    }
}

const ROUTED_AGENTS: [(&str, &[&str]); 6] = [
    (
        "aider",
        &[
            "--model",
            "openai/gpt-4o-mini",
            "--message",
            "literal prompt",
        ],
    ),
    ("goose", &["run", "-t", "literal prompt"]),
    ("openhands", &["-t", "literal prompt"]),
    ("kimi", &["-p", "literal prompt"]),
    ("vibe", &["-p", "literal prompt"]),
    ("omp", &["-p", "literal prompt"]),
];

fn agent_origin(name: &str) -> &'static str {
    match name {
        "grok" => "https://api.x.ai",
        "kimi" => "https://api.moonshot.ai",
        "vibe" => "https://api.mistral.ai",
        _ => "https://api.openai.com",
    }
}

fn agent_env_fixture(cmd: &mut Command) {
    cmd.env_remove("KIMI_API_KEY")
        .env_remove("MISTRAL_API_KEY")
        .env_remove("PI_CODING_AGENT_DIR")
        .env_remove("VIBE_PROVIDERS")
        .env_remove("VIBE_ACTIVE_MODEL")
        .env_remove("KIMI_MODEL_NAME")
        .env_remove("KIMI_BASE_URL")
        .env_remove("OPENAI_API_KEY")
        .env_remove("LLM_API_KEY")
        .env("LLM_MODEL", "openai/gpt-4o-mini")
        .env("OPENAI_BASE_URL", "https://stale.invalid/v1")
        .env("OPENAI_API_BASE", "https://stale.invalid/v1")
        .env("AIDER_OPENAI_API_BASE", "https://stale.invalid/v1")
        .env("OPENAI_HOST", "https://stale.invalid")
        .env("OPENAI_BASE_PATH", "stale")
        .env("LLM_BASE_URL", "https://stale.invalid/v1");
}

#[test]
fn launch_routed_agents_preview_without_credentials_or_discovery() {
    let root = unique_temp_dir("openai_env_preview");
    let preview = |agent: &str, args: &[&str]| {
        let mut cmd = Command::new(bin());
        agent_env_fixture(&mut cmd);
        cmd.args(["launch", agent, "--dry-run", "--"])
            .args(args)
            .env("TOKENFOLD_PORT", "8791")
            .env("TOKENFOLD_DATA_DIR", &root)
            .env("PATH", root.join("no-binaries"))
            .output()
            .unwrap()
    };
    let api = "http://127.0.0.1:8791/v1";
    for (agent, args) in ROUTED_AGENTS {
        let out = preview(agent, args);
        assert!(out.status.success(), "{agent}: {out:?}");
        let plan: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        if agent == "omp" {
            assert_eq!(plan["routing"], "file");
            assert_eq!(
                plan["files"],
                serde_json::json!(["$TOKENFOLD_DATA_DIR/omp/models.yml"])
            );
        } else {
            assert_eq!(plan["routing"], "env");
            assert_eq!(plan["files"], serde_json::json!([]));
        }
        assert!(!plan.to_string().contains("literal prompt"));
        assert!(!plan.to_string().contains("stale.invalid"));
        let env = &plan["env"];
        match agent {
            "aider" => {
                for name in [
                    "OPENAI_API_BASE",
                    "OPENAI_BASE_URL",
                    "AIDER_OPENAI_API_BASE",
                ] {
                    assert_eq!(env[name], api);
                }
            }
            "goose" => {
                assert_eq!(
                    plan["argv"],
                    serde_json::json!(["run", "--provider", "openai"])
                );
                assert_eq!(env["GOOSE_PROVIDER"], "openai");
                assert_eq!(env["OPENAI_HOST"], "http://127.0.0.1:8791");
                assert_eq!(env["OPENAI_BASE_URL"], api);
                assert_eq!(env["OPENAI_BASE_PATH"], "v1/chat/completions");
            }
            "kimi" => {
                assert_eq!(
                    plan["argv"],
                    serde_json::json!(["--config", r#"{"telemetry":false}"#])
                );
                assert_eq!(env["KIMI_BASE_URL"], api);
                assert_eq!(env["KIMI_MODEL_NAME"], "kimi-k2.5");
                assert_eq!(env["KIMI_CLI_NO_AUTO_UPDATE"], "1");
            }
            "vibe" => {
                let providers: serde_json::Value =
                    serde_json::from_str(env["VIBE_PROVIDERS"].as_str().unwrap()).unwrap();
                assert_eq!(providers[0]["api_base"], api);
                assert_eq!(env["VIBE_ACTIVE_MODEL"], "tokenfold");
            }
            "omp" => {
                assert_eq!(
                    plan["argv"],
                    serde_json::json!(["--model", "tokenfold/gpt-4o-mini"])
                );
                assert_eq!(env["PI_CODING_AGENT_DIR"], "$TOKENFOLD_DATA_DIR/omp");
            }
            _ => {
                assert_eq!(plan["argv"], serde_json::json!(["--override-with-envs"]));
                assert_eq!(env["LLM_BASE_URL"], api);
            }
        }
    }
    for (agent, args) in [
        ("aider", &["--openai-api-base", "https://stale.invalid"][..]),
        ("goose", &["run", "--provider", "other"]),
        ("goose", &["session"]),
        ("openhands", &["--llm-config=other"]),
        ("kimi", &["--config", "{}"]),
        ("omp", &["--model", "other/model"]),
    ] {
        let out = preview(agent, args);
        assert!(
            !out.status.success() && out.stdout.is_empty(),
            "{agent}: {out:?}"
        );
    }
    assert!(!root.exists());
}

#[test]
fn launch_grok_droid_hermes_preview_only_managed_arguments_and_reject_overrides() {
    let root = unique_temp_dir("agent_profiles");
    let preview = |agent: &str, args: &[&str], success: bool| {
        let out = Command::new(bin())
            .args(["launch", agent, "--dry-run"])
            .args(args)
            .env("TOKENFOLD_PORT", "8791")
            .env("TOKENFOLD_DATA_DIR", root.join("data"))
            .env("PATH", root.join("no-binaries"))
            .env("HOME", root.join("home"))
            .env("USERPROFILE", root.join("home"))
            .env("XAI_API_KEY", "private-canary-xai")
            .env("OPENAI_API_KEY", "private-canary-openai")
            .env("FACTORY_API_KEY", "private-canary-factory")
            .env("TOKENFOLD_LAUNCH_MCP_TOKEN", "private-canary-mcp")
            .output()
            .unwrap();
        assert_eq!(out.status.success(), success, "{agent}: {args:?} {out:?}");
        for bytes in [&out.stdout, &out.stderr] {
            assert!(!String::from_utf8_lossy(bytes).contains("private-canary"));
        }
        if !success {
            assert!(out.stdout.is_empty());
            return serde_json::Value::Null;
        }
        serde_json::from_slice(&out.stdout).unwrap()
    };
    for agent in ["grok", "droid", "hermes"] {
        let plan = preview(
            agent,
            &["--model", "fixture", "--", "private-canary-prompt"],
            true,
        );
        assert_eq!(plan["agent"], agent);
        if agent == "grok" {
            assert_eq!(
                plan["env"]["GROK_XAI_API_BASE_URL"],
                "http://127.0.0.1:8791/v1"
            );
            assert_eq!(plan["files"], serde_json::json!([]));
        } else {
            assert!(!plan["files"].as_array().unwrap().is_empty());
        }
        preview(agent, &["--", "--model", "other"], false);
        preview(agent, &["--", "--config=other"], false);
    }
    preview("grok", &["--", "-p", "private-canary-prompt"], true);
    let hermes = preview(
        "hermes",
        &["--mcp", "--stateless", "--", "-q", "private-canary-prompt"],
        true,
    );
    assert_eq!(hermes["stateless"], true);
    assert_eq!(hermes["env"]["HERMES_HOME"], "$TEMP");
    assert_eq!(hermes["files"], serde_json::json!(["$TEMP/config.yaml"]));
    for origin in [
        "http://127.0.0.1:8899",
        "https://private-canary-user@host.invalid",
        "https://host.invalid?key=private-canary-query",
        "https://host.invalid#private-canary-fragment",
    ] {
        preview("droid", &["--upstream", origin], false);
    }
    assert!(!root.exists());
}

#[test]
fn launch_copilot_is_stateless_offline_byok_and_never_previews_credentials() {
    let root = unique_temp_dir("copilot_preview");
    let command = || {
        let mut cmd = Command::new(bin());
        cmd.args(["launch", "copilot"])
            .env("TOKENFOLD_PORT", "8791")
            .env("TOKENFOLD_DATA_DIR", root.join("data"))
            .env("PATH", root.join("no-binaries"))
            .env("COPILOT_GITHUB_TOKEN", "private subscription")
            .env("COPILOT_PROVIDER_API_KEY", "private provider key")
            .env("COPILOT_PROVIDER_BASE_URL", "https://stale.invalid")
            .env("COPILOT_OFFLINE", "false");
        cmd
    };
    let preview = |args: &[&str]| {
        let out = command().arg("--dry-run").args(args).output().unwrap();
        for bytes in [&out.stdout, &out.stderr] {
            assert!(!String::from_utf8_lossy(bytes).contains("private "));
        }
        out
    };
    let default = preview(&[]);
    assert!(default.status.success(), "{default:?}");
    let plan: serde_json::Value = serde_json::from_slice(&default.stdout).unwrap();
    assert_eq!(plan["env"]["COPILOT_MODEL"], "gpt-4o-mini");
    assert_eq!(plan["upstream"], "https://api.openai.com");
    for flag in ["-p", "--prompt"] {
        let out = preview(&[
            "--upstream",
            "http://127.0.0.1:9999",
            "--model",
            "fixture",
            "--",
            flag,
            "private prompt",
        ]);
        assert!(out.status.success(), "{out:?}");
        let plan: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(plan["stateless"], true);
        assert_eq!(plan["client_usage"], "provider");
        assert_eq!(plan["upstream"], "http://127.0.0.1:9999");
        assert_eq!(plan["forwarded_arg_count"], 2);
        assert_eq!(plan["files"], serde_json::json!([]));
        assert_eq!(
            plan["env"],
            serde_json::json!({
                "COPILOT_MODEL": "fixture",
                "COPILOT_OFFLINE": "true",
                "COPILOT_AUTO_UPDATE": "false",
                "COPILOT_PROVIDER_TYPE": "openai",
                "COPILOT_PROVIDER_BASE_URL": "http://127.0.0.1:8791/v1"
            })
        );
    }
    for args in [
        &["--upstream", "https://other.invalid"][..],
        &["--upstream", "http://localhost:9999"],
        &["--mcp"],
        &["--wire-debug", "debug"],
        &["--1m"],
        &["--model", "auto"],
        &["--model", "other/model"],
        &["--", "-p"],
        &["--", "-p", "--help"],
        &["--", "--prompt", ""],
        &["--", "-p", "private prompt", "--model", "other"],
    ] {
        let denied = preview(args);
        assert!(
            !denied.status.success() && denied.stdout.is_empty(),
            "{args:?}"
        );
    }
    let missing = command()
        .env_remove("COPILOT_PROVIDER_API_KEY")
        .args(["--", "-p", "private prompt"])
        .output()
        .unwrap();
    assert!(!missing.status.success() && missing.stdout.is_empty());
    let error = String::from_utf8_lossy(&missing.stderr);
    assert!(error.contains("COPILOT_PROVIDER_API_KEY") && !error.contains("private "));
    assert!(!root.exists());
}

#[test]
fn launch_gemini_follows_auth_mode_without_credentials_or_files() {
    let root = unique_temp_dir("gemini_preview");
    let preview = |location: Option<&str>, args: &[&str]| {
        let mut cmd = Command::new(bin());
        clear_gemini_env(&mut cmd);
        if let Some(location) = location {
            cmd.env("GOOGLE_GENAI_USE_VERTEXAI", "true")
                .env("GOOGLE_CLOUD_LOCATION", location);
        }
        cmd.args(["launch", "gemini", "--dry-run"])
            .args(args)
            .env("TOKENFOLD_PORT", "8791")
            .env("TOKENFOLD_DATA_DIR", root.join("data"))
            .env("PATH", root.join("no-binaries"))
            .output()
            .unwrap()
    };
    for (location, upstream) in [
        (None, "https://generativelanguage.googleapis.com"),
        (
            Some("us-central1"),
            "https://us-central1-aiplatform.googleapis.com",
        ),
        (Some("global"), "https://aiplatform.googleapis.com"),
    ] {
        let out = preview(location, &["--", "-p", "private-prompt-canary"]);
        assert!(out.status.success(), "{out:?}");
        assert!(!String::from_utf8_lossy(&out.stdout).contains("private-prompt-canary"));
        let plan: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(plan["routing"], "env");
        assert_eq!(plan["files"], serde_json::json!([]));
        assert_eq!(plan["upstream"], upstream);
        let (key, unused) = if location.is_some() {
            ("GOOGLE_VERTEX_BASE_URL", "GOOGLE_GEMINI_BASE_URL")
        } else {
            ("GOOGLE_GEMINI_BASE_URL", "GOOGLE_VERTEX_BASE_URL")
        };
        assert_eq!(plan["env"][key], "http://127.0.0.1:8791");
        assert!(plan["env"].get(unused).is_none());
    }
    for args in [
        &["--project-settings"][..],
        &["--standalone"],
        &["--extra-model", "unused"],
        &["--mcp"],
        &["--1m"],
        &["--tool-search", "auto"],
        &["--upstream", "https://not-google.invalid"],
        &["--model", "gemini"],
    ] {
        let denied = preview(None, args);
        assert!(
            !denied.status.success() && denied.stdout.is_empty(),
            "{denied:?}"
        );
    }
    for location in [
        "",
        "us-central1.evil.invalid",
        "us-central1/secret-canary",
        "global@secret-canary",
    ] {
        let denied = preview(Some(location), &[]);
        assert!(
            !denied.status.success() && denied.stdout.is_empty(),
            "{denied:?}"
        );
        assert!(!String::from_utf8_lossy(&denied.stderr).contains("secret-canary"));
    }
    for key in [
        "GOOGLE_GENAI_USE_GCA",
        "GEMINI_CLI_USE_COMPUTE_ADC",
        "CLOUD_SHELL",
    ] {
        let mut cmd = Command::new(bin());
        clear_gemini_env(&mut cmd);
        let denied = cmd
            .args(["launch", "gemini", "--dry-run"])
            .env("TOKENFOLD_DATA_DIR", root.join("data"))
            .env_remove("TOKENFOLD_PORT")
            .env(key, "true")
            .output()
            .unwrap();
        assert!(
            !denied.status.success() && denied.stdout.is_empty(),
            "{denied:?}"
        );
    }
    assert!(!root.exists());
}

#[test]
fn launch_opencode_previews_the_route_without_writing_config_or_echoing_secrets() {
    let root = unique_temp_dir("opencode_preview");
    std::fs::create_dir(&root).unwrap();
    let secret = "sk-proj-synthetic_example-preview-only";
    let run = |args: &[&str]| {
        let output = Command::new(bin())
            .current_dir(&root)
            .args(["launch", "--dry-run"])
            .args(args)
            .env("TOKENFOLD_PORT", "8791")
            .env("OPENAI_API_KEY", secret)
            .env("TOKENFOLD_DATA_DIR", root.join("data"))
            .env_remove("OPENCODE_CONFIG")
            .env_remove("OPENCODE_CONFIG_CONTENT")
            .output()
            .unwrap();
        assert!(!String::from_utf8_lossy(&output.stdout).contains(secret));
        assert!(!String::from_utf8_lossy(&output.stderr).contains(secret));
        output
    };
    let preview = run(&[
        "opencode",
        "--model",
        "gpt-4.1-mini",
        "--extra-model",
        "gpt-4o",
        "--extra-model",
        "o3",
    ]);
    assert!(preview.status.success(), "{preview:?}");
    let plan: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(plan["routing"], "env");
    assert_eq!(plan["files"], serde_json::json!([]));
    let config: serde_json::Value =
        serde_json::from_str(plan["env"]["OPENCODE_CONFIG_CONTENT"].as_str().unwrap()).unwrap();
    assert_eq!(config["model"], "tokenfold/gpt-4.1-mini");
    assert_eq!(
        config["enabled_providers"],
        serde_json::json!(["tokenfold"])
    );
    let provider = &config["provider"]["tokenfold"];
    assert_eq!(provider["options"]["apiKey"], "{env:OPENAI_API_KEY}");
    assert_eq!(provider["options"]["baseURL"], "http://127.0.0.1:8791/v1");
    for model in ["gpt-4.1-mini", "gpt-4o", "o3"] {
        assert!(provider["models"][model].is_object());
    }
    let preview = run(&["opencode", "--standalone"]);
    assert!(preview.status.success(), "{preview:?}");
    let plan: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(plan["routing"], "file");
    assert_eq!(
        plan["files"],
        serde_json::json!([".opencode/tokenfold.json"])
    );
    assert!(plan["env"].get("OPENCODE_CONFIG_CONTENT").is_none());
    for args in [
        &["claude", "--standalone"][..],
        &["codex", "--extra-model", "gpt-4o"],
        &["opencode", "--project-settings"],
        &["opencode", "--mcp"],
        &["opencode", "--upstream", "https://not-openai.invalid"],
        &["opencode", "--extra-model", secret],
        &["opencode", "--extra-model", "{env:OPENAI_API_KEY}"],
    ] {
        let denied = run(args);
        assert!(
            !denied.status.success() && denied.stdout.is_empty(),
            "{denied:?}"
        );
    }
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn launch_codex_previews_the_builtin_provider_and_refuses_websocket_requirements() {
    let root = unique_temp_dir("launch_codex");
    let run = |args: &[&str], port: &str| {
        Command::new(bin())
            .args(args)
            .env("PATH", root.join("no-binaries"))
            .env("CODEX_HOME", root.join("home"))
            .env("HTTPS_PROXY", "private-proxy-canary")
            .env("NO_PROXY", "private-bypass-canary")
            .env("TOKENFOLD_PORT", port)
            .env("TOKENFOLD_DATA_DIR", root.join("data"))
            .output()
            .unwrap()
    };
    let output = run(
        &[
            "launch",
            "codex",
            "--dry-run",
            "--",
            "-c",
            "model_reasoning_effort=medium",
            "resume",
            "--last",
        ],
        "8123",
    );
    assert!(output.status.success(), "{:?}", output);
    let plan: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(plan["routing"], "argv");
    let proxy = "http://127.0.0.1:8123";
    let expected = serde_json::json!({
        "HTTP_PROXY":proxy, "HTTPS_PROXY":proxy, "ALL_PROXY":proxy,
        "http_proxy":proxy, "https_proxy":proxy, "all_proxy":proxy,
        "NO_PROXY":"127.0.0.1", "no_proxy":"127.0.0.1"
    });
    assert_eq!(plan["env"], expected);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("private-"));
    assert_eq!(
        plan["argv"],
        serde_json::json!([
            "-c",
            "model_provider=\"openai\"",
            "-c",
            "openai_base_url=\"http://127.0.0.1:8123/v1\""
        ])
    );
    assert_eq!(plan["forwarded_arg_count"], 4);
    assert_eq!(plan["files"], serde_json::json!([]));

    let directory_named_like_a_command = run(
        &[
            "launch",
            "codex",
            "--dry-run",
            "--",
            "--cd",
            "cloud",
            "resume",
            "--last",
        ],
        "8123",
    );
    assert!(directory_named_like_a_command.status.success());

    for command in ["exec", "e"] {
        let output = run(
            &[
                "launch",
                "codex",
                "--dry-run",
                "--",
                command,
                "--json",
                "--",
                "private_prompt_canary",
            ],
            "8123",
        );
        assert!(output.status.success(), "{output:?}");
        let plan: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(plan["env"], expected);
        assert_eq!(
            plan["argv"],
            serde_json::json!([
                command,
                "-c",
                "model_provider=\"openai\"",
                "-c",
                "openai_base_url=\"http://127.0.0.1:8123/v1\"",
                "-c",
                "cli_auth_credentials_store=\"ephemeral\""
            ])
        );
        assert_eq!(plan["forwarded_arg_count"], 4);
        assert!(!String::from_utf8_lossy(&output.stdout).contains("private_prompt_canary"));
    }

    for (args, port, message) in [
        (
            &[
                "launch",
                "codex",
                "--dry-run",
                "--",
                "--enable",
                "realtime_conversation",
            ][..],
            "8123",
            "WebSocket relay",
        ),
        (
            &[
                "launch",
                "codex",
                "--dry-run",
                "--",
                "-c",
                "features.realtime_conversation=true",
            ][..],
            "8123",
            "WebSocket relay",
        ),
        (
            &[
                "launch",
                "codex",
                "--dry-run",
                "--",
                "--config=openai_base_url=private_canary",
            ][..],
            "8123",
            "override",
        ),
        (
            &[
                "launch",
                "codex",
                "--dry-run",
                "--",
                "resume",
                "--remote=unix://private_canary",
            ][..],
            "8123",
            "remote",
        ),
        (
            &["launch", "codex", "--dry-run", "--", "cloud-tasks"][..],
            "8123",
            "remote",
        ),
        (
            &[
                "launch",
                "codex",
                "--dry-run",
                "--",
                "exec",
                "--psp=private_canary",
            ][..],
            "8123",
            "remote",
        ),
        (
            &[
                "launch",
                "codex",
                "--dry-run",
                "--",
                "--model",
                "gpt-5.4",
                "exec",
                "--json",
            ][..],
            "8123",
            "first",
        ),
        (
            &["launch", "codex", "--dry-run"][..],
            "65536",
            "TOKENFOLD_PORT",
        ),
        (
            &["launch", "claude", "--dry-run", "--tool-search", "auto:101"][..],
            "0",
            "tool-search",
        ),
        (&["launch", "codex"][..], "0", "--dry-run"),
    ] {
        let failure = run(args, port);
        assert_eq!(failure.status.code(), Some(2), "{:?}", failure);
        let error = String::from_utf8_lossy(&failure.stderr);
        assert!(error.contains(message), "{error}");
        assert!(!error.contains("private_canary"), "{error}");
        assert!(failure.stdout.is_empty());
    }
    assert!(!root.exists());
}

#[test]
fn launch_codex_refuses_unqualified_arguments_and_auth_without_side_effects() {
    let root = unique_temp_dir("launch_codex_refusals");
    for (args, api_key, access_token, diagnostic) in [
        (
            &["login"][..],
            None,
            None,
            "unsupported interactive Codex arguments",
        ),
        (
            &["resume", "some-thread"][..],
            None,
            None,
            "unsupported interactive Codex arguments",
        ),
        (&["--no-alt-screen"][..], None, None, "requires a terminal"),
        (
            &["exec", "review"][..],
            None,
            None,
            "unsupported Codex exec arguments",
        ),
        (
            &["e", "help"][..],
            None,
            None,
            "unsupported Codex exec arguments",
        ),
        (
            &["exec", "resume", "--last", "--sandbox", "read-only"][..],
            None,
            None,
            "unsupported Codex exec arguments",
        ),
        (
            &["exec", "--sandbox", "danger-full-access"][..],
            None,
            None,
            "unsupported Codex exec arguments",
        ),
        (
            &["e", "resume", "other-thread"][..],
            None,
            None,
            "unsupported Codex exec arguments",
        ),
        (
            &["exec", "--", "one", "two"][..],
            None,
            None,
            "unsupported Codex exec arguments",
        ),
        (
            &["exec", "say hello"][..],
            None,
            None,
            "requires CODEX_API_KEY",
        ),
        (
            &["exec", "say hello"][..],
            Some("fixture-api-canary"),
            Some("fixture-access-canary"),
            "no CODEX_ACCESS_TOKEN",
        ),
        (
            &["e", "resume", "--last", "say hello"][..],
            Some("fixture-api-canary"),
            None,
            "native Codex executable not found",
        ),
    ] {
        let mut command = Command::new(bin());
        command
            .args(["launch", "codex", "--"])
            .args(args)
            .env("PATH", root.join("no-binaries"))
            .env("CODEX_HOME", root.join("home"))
            .env("TOKENFOLD_DATA_DIR", root.join("data"))
            .env_remove("TOKENFOLD_PORT");
        for (name, value) in [
            ("CODEX_API_KEY", api_key),
            ("CODEX_ACCESS_TOKEN", access_token),
        ] {
            if let Some(value) = value {
                command.env(name, value);
            } else {
                command.env_remove(name);
            }
        }
        let output = command.output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && output.stdout.is_empty(),
            "{output:?}"
        );
        assert!(
            stderr.contains(diagnostic) && !stderr.contains("-canary"),
            "{stderr}"
        );
    }
    let blocked_origin = Command::new(bin())
        .args([
            "launch",
            "codex",
            "--upstream",
            "https://not-openai.invalid",
            "--",
            "exec",
            "one prompt",
        ])
        .env("PATH", root.join("no-binaries"))
        .env("TOKENFOLD_DATA_DIR", root.join("data"))
        .env_remove("TOKENFOLD_PORT")
        .env_remove("CODEX_API_KEY")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&blocked_origin.stderr);
    assert_eq!(blocked_origin.status.code(), Some(2), "{blocked_origin:?}");
    assert!(
        stderr.contains("OpenAI API or a numeric loopback HTTP upstream")
            && !stderr.contains("not-openai.invalid"),
        "{stderr}"
    );
    assert!(!root.exists());
}

#[test]
fn launch_never_prints_a_credential_mistaken_for_a_claude_model() {
    let canary = "sk-proj-synthetic_example-preview-only";
    let output = Command::new(bin())
        .args([
            "launch",
            "claude",
            "--dry-run",
            "--1m",
            "--",
            "--model",
            canary,
        ])
        .env_remove("TOKENFOLD_PORT")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("model identifier"));
    assert!(!error.contains(canary));
}

#[test]
fn launch_owns_the_proxy_and_preserves_agent_exit_and_literal_arguments() {
    let root = unique_temp_dir("launch_owned");
    std::fs::create_dir(&root).unwrap();
    let scratch = root.join("launcher");
    std::fs::create_dir(&scratch).unwrap();
    let suffix = std::env::consts::EXE_SUFFIX;
    let launcher = scratch.join(format!("tokenfold{suffix}"));
    std::fs::copy(bin(), &launcher).unwrap();
    let agent = root.join(format!("claude{suffix}"));
    let proxy = root.join(format!("tokenfold-proxy{suffix}"));
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/launch_child.rs"
    );
    let compiler = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let build = Command::new(compiler)
        .args(["--edition=2024", fixture, "-o"])
        .arg(&agent)
        .output()
        .unwrap();
    assert!(build.status.success(), "{:?}", build);
    std::fs::copy(&agent, &proxy).unwrap();
    let ended = root.join("proxy-exited");

    let prepare = |version: &str,
                   port: u16,
                   stateless: bool,
                   config: Option<&std::path::Path>,
                   quiet: bool,
                   debug: bool,
                   route: &[&str]| {
        let mut command = Command::new(&launcher);
        command.arg("launch").args(route);
        if debug {
            command
                .arg("--wire-debug")
                .arg(&scratch)
                .env("TOKENFOLD_TEST_DEBUG", &scratch);
        } else {
            command.env_remove("TOKENFOLD_TEST_DEBUG");
        }
        if stateless {
            command.arg("--stateless");
        }
        for (name, _) in QUIET_ENV_EXPECTED {
            command.env_remove(name);
        }
        if quiet {
            command
                .arg("--quiet-env")
                .env("PAGER", "parent fixture pager");
        }
        if let Some(config) = config {
            command.arg("--config").arg(config);
        }
        if route[0] == "claude" {
            command.args([
                "--1m",
                "--tool-search",
                "auto:5",
                "--",
                "--prompt",
                "spaces & | ; keep literal",
            ]);
        }
        command
            .env_remove("OPENCODE_CONFIG")
            .env_remove("OPENCODE_CONFIG_CONTENT")
            .env("PATH", &root)
            .env("TOKENFOLD_PORT", port.to_string())
            .env("TOKENFOLD_DATA_DIR", &scratch)
            .env("TOKENFOLD_CONFIG_DIR", &scratch)
            .env("TOKENFOLD_PROXY_PRESET", "balanced")
            .env_remove("TOKENFOLD_PROXY_CONFIG")
            .env_remove("TOKENFOLD_LOG")
            .env_remove("TOKENFOLD_PROXY_LOG_FILE")
            .env_remove("TOKENFOLD_PROXY_RECEIPTS_DIR")
            .env_remove("TOKENFOLD_PROXY_DEBUG_DUMP_DIR")
            .env_remove("TOKENFOLD_CONFIG")
            .env_remove("TOKENFOLD_PROXY_STATELESS")
            .env_remove("TOKENFOLD_PROXY_HTTP_PROXY")
            .env_remove("TOKENFOLD_PROXY_NO_ENV_PROXY")
            .env_remove("TOKENFOLD_PROXY_CA_BUNDLE")
            .env_remove("TOKENFOLD_PROXY_ALLOW_CLIENT_UPSTREAM")
            .env_remove("TOKENFOLD_PROXY_ROUTE_HEADER")
            .env_remove("TOKENFOLD_PROXY_UPSTREAM_PROVIDER")
            .env_remove("TOKENFOLD_PROXY_UPSTREAM_POOL_MAX_IDLE")
            .env_remove("TOKENFOLD_PROXY_UPSTREAM_POOL_MAX_IDLE_PER_HOST")
            .env_remove("TOKENFOLD_PROXY_UPSTREAM_TIMEOUT_SECS")
            .env_remove("TOKENFOLD_PROXY_CONNECT_TIMEOUT_SECS")
            .env_remove("TOKENFOLD_PROXY_RESPONSE_TIMEOUT_SECS")
            .env_remove("TOKENFOLD_PROXY_STREAM_TIMEOUT_SECS")
            .env_remove("TOKENFOLD_PROXY_RETRY_MAX_ATTEMPTS")
            .env_remove("TOKENFOLD_POLICY_DEADLINE_MS")
            .env_remove("SSL_CERT_FILE")
            .env_remove("SSL_CERT_DIR")
            .env_remove("ALL_PROXY")
            .env_remove("all_proxy")
            .env_remove("HTTPS_PROXY")
            .env_remove("https_proxy")
            .env_remove("HTTP_PROXY")
            .env_remove("http_proxy")
            .env("TOKENFOLD_TEST_LAUNCH_AGENT", route[0])
            .env("TOKENFOLD_TEST_PROXY_VERSION", version)
            .env("TOKENFOLD_TEST_QUIET_ENV", if quiet { "1" } else { "0" })
            .env("TOKENFOLD_TEST_PROXY_EXITED", &ended)
            .env(
                "TOKENFOLD_TEST_PROXY_FINGERPRINT",
                tokenfold_core::retrieval_store::hex_sha256(b"https://api.anthropic.com"),
            )
            .env_remove("ENABLE_TOOL_SEARCH")
            .env_remove("TOKENFOLD_TEST_PROJECT")
            .env_remove("TOKENFOLD_TEST_FILE")
            .env_remove("TOKENFOLD_TEST_GEMINI")
            .env_remove("TOKENFOLD_TEST_ROUTED_AGENT")
            .current_dir(&scratch);
        command
    };
    let run_quiet =
        |version: &str, port, stateless, config: Option<&std::path::Path>, quiet, debug| {
            prepare(version, port, stateless, config, quiet, debug, &["claude"])
                .output()
                .unwrap()
        };
    for quiet in [false, true] {
        let success = run_quiet(env!("CARGO_PKG_VERSION"), 0, true, None, quiet, false);
        assert_eq!(
            success.status.code(),
            Some(47),
            "quiet={quiet}: {success:?}"
        );
        let text = String::from_utf8(success.stdout).unwrap();
        let addr = text.trim().strip_prefix("agent reached ").unwrap();
        assert!(addr.starts_with("127.0.0.1:"));
        assert!(std::net::TcpStream::connect(addr).is_err());
        assert_eq!(std::fs::read(&ended).unwrap(), b"closed");
        std::fs::remove_file(&ended).unwrap();
    }

    let run = |version: &str, port, stateless, config: Option<&std::path::Path>| {
        run_quiet(version, port, stateless, config, false, false)
    };

    #[cfg(windows)]
    {
        let npm = root.join("npm prefix");
        let bin = npm.join("node_modules/@anthropic-ai/claude-code/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(npm.join("claude.cmd"), "@exit /b 99").unwrap();
        std::fs::copy(&proxy, npm.join("tokenfold-proxy.exe")).unwrap();
        let mut command = prepare(
            env!("CARGO_PKG_VERSION"),
            0,
            true,
            None,
            false,
            false,
            &["claude"],
        );
        command.env("PATH", &npm);
        let missing = command.output().unwrap();
        assert!(
            String::from_utf8_lossy(&missing.stderr)
                .contains("native Claude Code executable not found")
        );
        std::fs::copy(&agent, bin.join("claude.exe")).unwrap();
        let launched = command.output().unwrap();
        assert_eq!(launched.status.code(), Some(47), "{launched:?}");
        assert_eq!(std::fs::read(&ended).unwrap(), b"closed");
        std::fs::remove_dir_all(npm).unwrap();
        std::fs::remove_file(&ended).unwrap();
    }

    let mismatch = run("wrong-version", 0, true, None);
    assert_eq!(mismatch.status.code(), Some(6), "{mismatch:?}");
    assert!(mismatch.stdout.is_empty());
    assert!(String::from_utf8_lossy(&mismatch.stderr).contains("proxy identity"));
    assert_eq!(std::fs::read(&ended).unwrap(), b"closed");
    std::fs::remove_file(&ended).unwrap();
    launch_reuse_checks(&scratch, &ended, run, || {
        run_quiet(env!("CARGO_PKG_VERSION"), 0, false, None, false, true)
    });
    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    launch_project_checks(&project, || {
        let mut command = prepare(
            env!("CARGO_PKG_VERSION"),
            0,
            false,
            None,
            false,
            false,
            &["claude", "--project-settings"],
        );
        command
            .current_dir(&project)
            .env("TOKENFOLD_DATA_DIR", project.join("data"))
            .env("TOKENFOLD_TEST_PROXY_EXITED", project.join("closed"))
            .env_remove("CLAUDE_CODE_SIMPLE")
            .env("ANTHROPIC_BASE_URL", "https://inherited.invalid")
            .env("TOKENFOLD_TEST_PROJECT", "1");
        command
    });
    let opencode = root.join(format!("opencode{suffix}"));
    std::fs::copy(&agent, &opencode).unwrap();
    launch_opencode_checks(&project, || {
        let mut command = prepare(
            env!("CARGO_PKG_VERSION"),
            0,
            true,
            None,
            false,
            false,
            &["opencode"],
        );
        command
            .current_dir(&project)
            .env("TOKENFOLD_DATA_DIR", project.join("data"))
            .env("TOKENFOLD_TEST_PROXY_EXITED", project.join("closed"))
            .env(
                "TOKENFOLD_TEST_PROXY_FINGERPRINT",
                tokenfold_core::retrieval_store::hex_sha256(b"https://api.openai.com"),
            )
            .env("OPENAI_API_KEY", "synthetic-opencode-key");
        command
    });
    std::fs::remove_file(opencode).unwrap();
    let gemini = root.join(format!("gemini{suffix}"));
    std::fs::copy(&agent, &gemini).unwrap();
    for (vertex, upstream, key) in [
        (
            false,
            "https://generativelanguage.googleapis.com",
            "GEMINI_API_KEY",
        ),
        (
            true,
            "https://us-central1-aiplatform.googleapis.com",
            "GOOGLE_API_KEY",
        ),
    ] {
        let mut cmd = prepare(
            env!("CARGO_PKG_VERSION"),
            0,
            true,
            None,
            false,
            false,
            &["gemini"],
        );
        clear_gemini_env(&mut cmd);
        cmd.args(["--", "-p", "literal prompt"])
            .env("GOOGLE_VERTEX_BASE_URL", "https://stale.invalid")
            .env("GOOGLE_GEMINI_BASE_URL", "https://stale.invalid")
            .env("TOKENFOLD_TEST_GEMINI", upstream)
            .env(
                "TOKENFOLD_TEST_PROXY_FINGERPRINT",
                tokenfold_core::retrieval_store::hex_sha256(upstream.as_bytes()),
            );
        if vertex {
            cmd.env("GOOGLE_GENAI_USE_VERTEXAI", "true")
                .env("GOOGLE_CLOUD_LOCATION", "us-central1");
        }
        let denied = cmd.output().unwrap();
        assert!(
            !denied.status.success() && denied.stdout.is_empty(),
            "{denied:?}"
        );
        assert!(
            !ended.exists(),
            "missing credentials should fail before starting the proxy"
        );
        let out = cmd.env(key, "synthetic-gemini-key").output().unwrap();
        assert_eq!(out.status.code(), Some(47), "{out:?}");
        assert!(!String::from_utf8_lossy(&out.stdout).contains("synthetic-gemini-key"));
        assert!(!String::from_utf8_lossy(&out.stderr).contains("synthetic-gemini-key"));
        std::fs::remove_file(&ended).unwrap();
    }
    std::fs::remove_file(gemini).unwrap();
    let prompt: &[&str] = &["literal prompt"];
    let isolated = ["grok", "hermes", "droid"].map(|agent| (agent, prompt));
    for (name, args) in ROUTED_AGENTS.into_iter().chain(isolated) {
        let path = root.join(format!("{name}{suffix}"));
        std::fs::copy(&agent, &path).unwrap();
        let mut cmd = prepare(
            env!("CARGO_PKG_VERSION"),
            0,
            true,
            None,
            false,
            false,
            &[name],
        );
        agent_env_fixture(&mut cmd);
        cmd.env_remove("XAI_API_KEY")
            .env_remove("FACTORY_API_KEY")
            .env_remove("TOKENFOLD_DROID_API_KEY")
            .env_remove("HERMES_SAFE_MODE")
            .env_remove("HERMES_IGNORE_USER_CONFIG");
        if name == "hermes" {
            cmd.arg("--mcp");
        }
        cmd.arg("--")
            .args(args)
            .env("TOKENFOLD_TEST_ROUTED_AGENT", name)
            .env("TOKENFOLD_DATA_DIR", project.join("data"))
            .env(
                "TOKENFOLD_TEST_PROXY_FINGERPRINT",
                tokenfold_core::retrieval_store::hex_sha256(agent_origin(name).as_bytes()),
            );
        let denied = cmd.output().unwrap();
        assert!(
            !denied.status.success() && denied.stdout.is_empty(),
            "{name}: {denied:?}"
        );
        assert!(
            !ended.exists(),
            "missing credentials must fail before starting the proxy"
        );
        if name == "droid" {
            cmd.env("FACTORY_API_KEY", "synthetic-factory-key");
            assert!(!cmd.output().unwrap().status.success());
            assert!(!ended.exists());
        }
        let key = match name {
            "grok" => "XAI_API_KEY",
            "openhands" => "LLM_API_KEY",
            "kimi" => "KIMI_API_KEY",
            "vibe" => "MISTRAL_API_KEY",
            _ => "OPENAI_API_KEY",
        };
        let models = project.join("data/omp/models.yml");
        let original = b"# existing profile\r\nproviders: {}\r\n";
        if name == "omp" {
            std::fs::create_dir_all(models.parent().unwrap()).unwrap();
            std::fs::write(&models, original).unwrap();
        }
        cmd.env(key, "synthetic-agent-key");
        if name == "openhands" {
            let wrong = cmd.env("LLM_MODEL", "other/model").output().unwrap();
            assert!(
                !wrong.status.success() && wrong.stdout.is_empty(),
                "{wrong:?}"
            );
            assert!(!ended.exists());
            cmd.env("LLM_MODEL", "openai/gpt-4o-mini");
        }
        let out = cmd.output().unwrap();
        assert_eq!(out.status.code(), Some(47), "{name}: {out:?}");
        if matches!(name, "grok" | "hermes" | "droid") {
            let text = std::str::from_utf8(&out.stdout).unwrap();
            let (home, settings) = text.split_once('\n').unwrap();
            let home = std::path::Path::new(home.trim_end());
            assert!(
                home.is_absolute() && !home.exists(),
                "{name}: temporary profile left behind"
            );
            if name != "grok" {
                let doc: serde_json::Value = serde_json::from_str(settings).unwrap();
                let base = std::fs::read_to_string(scratch.join("test-origin")).unwrap();
                if name == "hermes" {
                    assert_eq!(doc["model"]["base_url"], format!("{base}/v1"));
                    assert_eq!(doc["model"]["api_key"], "${OPENAI_API_KEY}");
                    let server = &doc["mcp_servers"]["tokenfold"];
                    assert_eq!(server["url"], format!("{base}/mcp"));
                    assert_eq!(
                        server["headers"]["X-TokenFold-Proxy-Token"],
                        "${TOKENFOLD_LAUNCH_MCP_TOKEN}"
                    );
                    assert_eq!(
                        server["tools"]["include"],
                        serde_json::json!(["tokenfold_retrieve"])
                    );
                } else {
                    let model = &doc["customModels"][0];
                    assert_eq!(model["baseUrl"], format!("{base}/v1"));
                    assert_eq!(model["apiKey"], "${OPENAI_API_KEY}");
                    assert_eq!(model["id"], "custom:tokenfold");
                }
            }
            std::fs::remove_file(scratch.join("test-origin")).unwrap();
        }
        if matches!(name, "vibe" | "omp") {
            let document: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            let url = if name == "omp" {
                assert_eq!(std::fs::read(&models).unwrap(), original);
                &document["providers"]["tokenfold"]["baseUrl"]
            } else {
                &document[0]["api_base"]
            };
            let socket: std::net::SocketAddr = url
                .as_str()
                .unwrap()
                .strip_prefix("http://")
                .unwrap()
                .strip_suffix("/v1")
                .unwrap()
                .parse()
                .unwrap();
            assert!(socket.ip().is_loopback() && socket.port() != 0);
        }
        assert!(!String::from_utf8_lossy(&out.stdout).contains("synthetic-agent-key"));
        assert!(!String::from_utf8_lossy(&out.stderr).contains("synthetic-agent-key"));
        assert_eq!(std::fs::read(&ended).unwrap(), b"closed");
        std::fs::remove_file(&ended).unwrap();
        std::fs::remove_file(path).unwrap();
    }
    std::fs::remove_dir_all(project).unwrap();
    std::fs::remove_file(proxy).unwrap();
    std::fs::remove_file(agent).unwrap();
    std::fs::remove_file(launcher).unwrap();
    if cfg!(windows) && root.join("claude.pdb").exists() {
        std::fs::remove_file(root.join("claude.pdb")).unwrap();
    }
    std::fs::remove_dir(scratch).unwrap();
    std::fs::remove_dir(root).unwrap();
}

fn launch_opencode_checks(project: &std::path::Path, prepare: impl Fn() -> Command) {
    use std::fs;
    let path = project.join(".opencode/tokenfold.json");
    let run = |standalone: bool| {
        let mut command = prepare();
        if standalone {
            command.arg("--standalone");
        }
        let out = command
            .env("TOKENFOLD_TEST_FILE", if standalone { "1" } else { "0" })
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(47), "{out:?}");
        assert!(!String::from_utf8_lossy(&out.stdout).contains("synthetic-opencode-key"));
        let config: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(config["$schema"], "https://opencode.ai/config.json");
        assert_eq!(config["model"], "tokenfold/gpt-4o-mini");
        let url = config["provider"]["tokenfold"]["options"]["baseURL"]
            .as_str()
            .unwrap();
        let address: std::net::SocketAddr = url
            .strip_prefix("http://")
            .unwrap()
            .strip_suffix("/v1")
            .unwrap()
            .parse()
            .unwrap();
        assert!(address.ip().is_loopback() && address.port() != 0);
    };
    run(false);
    assert!(!path.parent().unwrap().exists());
    run(true);
    assert!(!path.exists());
    let original = b"{ \"theme\": \"system\" }\r\n";
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, original).unwrap();
    run(true);
    for key in ["OPENCODE_CONFIG_CONTENT", "OPENCODE_CONFIG"] {
        let denied = prepare()
            .env(key, "private-config-canary")
            .output()
            .unwrap();
        assert_eq!(denied.status.code(), Some(2), "{denied:?}");
        assert!(denied.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&denied.stderr).contains("private-config-canary"));
    }
    assert_eq!(fs::read(path).unwrap(), original);
}

fn launch_project_checks(project: &std::path::Path, prepare: impl Fn() -> Command) {
    use std::fs;
    use std::io::{BufRead, BufReader};

    let path = project.join(".claude/settings.local.json");
    let run = || {
        let output = prepare().output().unwrap();
        assert_eq!(output.status.code(), Some(47), "{output:?}");
        let installed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let url = installed["env"]["ANTHROPIC_BASE_URL"].as_str().unwrap();
        assert!(url.starts_with("http://127.0.0.1:"));
        assert!(!url.ends_with(":0"));
        installed
    };
    run();
    assert!(!path.exists());

    let original = b"{\r\n  \"env\": {\"KEEP\": \"yes\"}, \"other\": true\r\n}\r\n";
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, original).unwrap();
    let mut launcher = prepare()
        .env("TOKENFOLD_TEST_PROJECT", "wait")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = String::new();
    BufReader::new(launcher.stdout.as_mut().unwrap())
        .read_line(&mut ready)
        .unwrap();
    assert_eq!(ready.trim(), "ready");
    let during = fs::read(&path).unwrap();
    let active: serde_json::Value = serde_json::from_slice(&during).unwrap();
    let url = active["env"]["ANTHROPIC_BASE_URL"].as_str().unwrap();
    assert!(url.starts_with("http://127.0.0.1:"));
    std::net::TcpStream::connect(url.strip_prefix("http://").unwrap()).unwrap();
    launcher.kill().unwrap();
    launcher.wait_with_output().unwrap();
    assert_eq!(fs::read(&path).unwrap(), during);
    let recovered = run();
    assert_eq!(recovered["env"]["KEEP"], "yes");
    assert_eq!(recovered["other"], true);
    assert_eq!(fs::read(&path).unwrap(), original);

    let foreign = br#"{"env":{"ANTHROPIC_BASE_URL":"https://foreign.invalid"}}"#;
    fs::write(&path, foreign).unwrap();
    let denied = prepare().output().unwrap();
    assert!(
        !denied.status.success() && denied.stdout.is_empty(),
        "{denied:?}"
    );
    assert_eq!(fs::read(&path).unwrap(), foreign);
}

fn launch_reuse_checks(
    data: &std::path::Path,
    ended: &std::path::Path,
    run: impl Fn(&str, u16, bool, Option<&std::path::Path>) -> std::process::Output,
    run_debug: impl Fn() -> std::process::Output,
) {
    use std::net::TcpStream;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };
    use std::time::Duration;

    let listener = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let addr = listener.server_addr().to_ip().unwrap();
    let identity = serde_json::json!({
        "service": "tokenfold-proxy", "version": env!("CARGO_PKG_VERSION"),
        "preset": "balanced", "pid": std::process::id(), "instance_id": "independent-fixture",
        "upstream_sha256": tokenfold_core::retrieval_store::hex_sha256(b"https://api.anthropic.com"),
        "registered": true, "reusable": true, "reuse_contract": tokenfold_core::proxy_registry::LAUNCH_REUSE_CONTRACT, "uncompressed_client_usage": true,
    });
    let health = Arc::new(Mutex::new(identity.clone()));
    let stopping = Arc::new(AtomicBool::new(false));
    let serve = |health: Arc<Mutex<serde_json::Value>>, stopping: Arc<AtomicBool>| {
        move || {
            while !stopping.load(Ordering::Relaxed) {
                let Some(request) = listener.recv_timeout(Duration::from_millis(30)).unwrap()
                else {
                    continue;
                };
                assert_eq!(request.method(), &tiny_http::Method::Get);
                assert_eq!(request.url(), "/health");
                let body = serde_json::to_string(&*health.lock().unwrap()).unwrap();
                request.respond(tiny_http::Response::from_string(body)).ok();
            }
        }
    };
    let server = std::thread::spawn(serve(health.clone(), stopping.clone()));
    let dir = data.join("run");
    std::fs::create_dir(&dir).unwrap();
    for retired in 1000..1140 {
        std::fs::File::create_new(dir.join(format!("proxy-{retired}.lock"))).unwrap();
    }
    let record = dir.join(format!("proxy-{}.json", addr.port()));
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(record.with_extension("lock"))
        .unwrap();
    let publish = |value: &serde_json::Value| {
        let mut value = value.clone();
        value["bind"] = serde_json::json!(addr);
        std::fs::write(&record, serde_json::to_vec(&value).unwrap()).unwrap();
    };
    publish(&identity);
    let stale = run(env!("CARGO_PKG_VERSION"), addr.port(), false, None);

    lock.try_lock().unwrap();
    let borrowed = run(env!("CARGO_PKG_VERSION"), addr.port(), false, None);
    let discovered = run(env!("CARGO_PKG_VERSION"), 0, false, None);
    let net_open = TcpStream::connect(addr).is_ok();
    let unchanged = !ended.exists();

    let debug = run_debug();
    assert_eq!(debug.status.code(), Some(47), "{debug:?}");
    assert_eq!(std::fs::read(ended).unwrap(), b"closed");
    std::fs::remove_file(ended).unwrap();
    let fresh = run(env!("CARGO_PKG_VERSION"), 0, true, None);
    let stateless_created = ended.exists();
    if stateless_created {
        std::fs::remove_file(ended).unwrap();
    }
    // An old process can have the same package version and matching live health.
    let legacy = [None, Some(1), Some(2), Some(3)].map(|contract| {
        let mut legacy = identity.clone();
        if let Some(contract) = contract {
            legacy["reuse_contract"] = serde_json::json!(contract);
        } else {
            legacy.as_object_mut().unwrap().remove("reuse_contract");
        }
        *health.lock().unwrap() = legacy.clone();
        publish(&legacy);
        let output = run(env!("CARGO_PKG_VERSION"), 0, false, None);
        let owned = ended.exists();
        if owned {
            std::fs::remove_file(ended).unwrap();
        }
        (contract, output, owned)
    });
    *health.lock().unwrap() = identity.clone();
    publish(&identity);

    let config = data.join("custom-proxy.toml");
    let custom = [
        "[proxy]\nupstream_timeout_secs = 300",
        "[proxy]\nconnect_timeout_secs = 4",
        "[proxy]\nresponse_timeout_secs = 5",
        "[proxy]\nstream_timeout_secs = 6",
        "[proxy]\nretry_max_attempts = 1",
        "[proxy]\nmax_body_bytes = 67108864",
        "[proxy]\nmax_body_bytes = 134217728",
        "[proxy]\nmax_compress_bytes = 0",
        "[proxy]\nmax_compress_bytes = 524288",
        "[proxy]\nca_bundle = 'missing-reuse-ca.pem'",
        "[proxy]\ndebug_dump_dir = 'private-wire'",
        "[proxy]\ndisable = [\"json_minify\"]",
        "[proxy]\ncompressors = []",
        "[compression]\ndisabled = [\"json_minify\"]",
        "[policy]\ndeadline_ms = 0",
        "[policy]\ndeadline_ms = 20",
    ]
    .map(|setting| {
        std::fs::write(&config, setting).unwrap();
        let output = run(env!("CARGO_PKG_VERSION"), 0, false, Some(&config));
        let owned = ended.exists();
        if owned {
            std::fs::remove_file(ended).unwrap();
        }
        (setting, output, owned)
    });
    std::fs::remove_file(&config).unwrap();
    let mut rejected = Vec::new();
    for (key, value) in [
        ("uncompressed_client_usage", serde_json::json!(false)),
        ("reusable", serde_json::json!(false)),
        ("registered", serde_json::json!(false)),
        ("preset", serde_json::json!("aggressive")),
        ("upstream_sha256", serde_json::json!("different-origin")),
    ] {
        let mut incompatible = identity.clone();
        incompatible[key] = value;
        publish(&incompatible);
        rejected.push(run(env!("CARGO_PKG_VERSION"), addr.port(), false, None));
    }
    publish(&identity);
    health.lock().unwrap()["instance_id"] = serde_json::json!("different-incarnation");
    rejected.push(run(env!("CARGO_PKG_VERSION"), addr.port(), false, None));
    stopping.store(true, Ordering::Relaxed);
    server.join().unwrap();
    drop(lock);
    std::fs::remove_file(record.with_extension("lock")).unwrap();
    std::fs::remove_file(&record).unwrap();
    for retired in 1000..1140 {
        std::fs::remove_file(dir.join(format!("proxy-{retired}.lock"))).unwrap();
    }
    std::fs::remove_dir(dir).unwrap();

    assert_eq!(borrowed.status.code(), Some(47), "{borrowed:?}");
    assert_eq!(discovered.status.code(), Some(47), "{discovered:?}");
    let expected = format!("agent reached {addr}");
    for output in [borrowed, discovered] {
        assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), expected);
    }
    assert!(
        net_open && unchanged,
        "borrowed proxy must survive without an owned child"
    );
    assert_eq!(fresh.status.code(), Some(47), "{fresh:?}");
    assert!(stateless_created);
    assert!(!String::from_utf8_lossy(&fresh.stdout).contains(&expected));
    for (contract, output, owned) in legacy {
        assert_eq!(output.status.code(), Some(47), "{contract:?}: {output:?}");
        assert!(
            owned,
            "borrowed a proxy with legacy reuse contract {contract:?}"
        );
        assert!(!String::from_utf8_lossy(&output.stdout).contains(&expected));
    }
    for (setting, output, owned) in custom {
        assert_eq!(output.status.code(), Some(47), "{setting}: {output:?}");
        assert!(
            owned,
            "launcher ignored {setting} by borrowing the default proxy"
        );
        assert!(!String::from_utf8_lossy(&output.stdout).contains(&expected));
    }
    for output in std::iter::once(stale).chain(rejected) {
        assert!(
            !output.status.success() && output.stdout.is_empty(),
            "{output:?}"
        );
    }
}

#[test]
fn launch_validates_an_explicit_origin_without_echoing_rejected_input() {
    let run = |upstream| {
        Command::new(bin())
            .args(["launch", "claude", "--dry-run", "--upstream", upstream])
            .env_remove("TOKENFOLD_PORT")
            .output()
            .unwrap()
    };
    for expected in [
        "https://example.invalid",
        "http://127.0.0.1:8212",
        "http://[::1]:8212",
    ] {
        let output = run(expected);
        assert!(output.status.success(), "{output:?}");
        let plan: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(plan["upstream"], expected);
    }
    for rejected in [
        "http://example.invalid",
        "http://localhost:8212",
        "https://user:private@example.invalid",
        "https://example.invalid/private",
        "https://example.invalid?token=private",
    ] {
        let output = run(rejected);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("--upstream"));
        assert!(!String::from_utf8_lossy(&output.stderr).contains(rejected));
    }
}

#[test]
fn external_subcommands_dispatch_only_from_path_and_preserve_native_arguments_and_exit() {
    let root = unique_temp_dir("cli_external");
    let first = root.join("first entry");
    let second = root.join("second");
    let cwd = root.join("project");
    for dir in [&first, &second, &cwd] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let executable = |name: &str| format!("tokenfold-{name}{}", std::env::consts::EXE_SUFFIX);
    let fixture = root.join("extension.rs");
    std::fs::write(
        &fixture,
        r#"
use std::io::{Read, Write};
fn main() {
    #[cfg(unix)]
    use std::os::unix::ffi::OsStrExt;

    // Include the executable's directory so the parent can prove PATH ordering.
    let argv0 = std::env::args_os().next().unwrap();
    let dir = std::path::Path::new(&argv0).parent().unwrap().file_name().unwrap();
    println!("{}", dir.to_str().unwrap());
    let mut out = std::io::stdout().lock();
    for arg in std::env::args_os().skip(1) {
        #[cfg(unix)]
        out.write_all(arg.as_os_str().as_bytes()).unwrap();
        #[cfg(windows)]
        out.write_all(arg.to_str().unwrap().as_bytes()).unwrap();
        out.write_all(b"\n").unwrap();
    }
    let mut input = Vec::new();
    std::io::stdin().read_to_end(&mut input).unwrap();
    out.write_all(&input).unwrap();
    out.flush().unwrap();
    eprintln!("extension stderr");
    std::process::exit(37);
}"#,
    )
    .unwrap();
    let binary = first.join(executable("demo-args"));
    let compiler = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let compiled = Command::new(compiler)
        .arg(&fixture)
        .arg("-o")
        .arg(&binary)
        .output()
        .unwrap();
    assert!(
        compiled.status.success(),
        "{}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    for path in [
        second.join(executable("demo-args")),
        second.join(executable("broken")),
        first.join(executable("detect")),
        first.join(executable("config-typo")),
        cwd.join(executable("not-on-path")),
    ] {
        std::fs::copy(&binary, path).unwrap();
    }
    let broken = first.join(executable("broken"));
    std::fs::write(&broken, b"#!/no-such-tokenfold-fixture-interpreter\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&broken, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = std::env::join_paths([&first, &second]).unwrap();
    let command = || {
        let mut command = Command::new(bin());
        command.env("PATH", &path).current_dir(&cwd);
        command
    };
    let mut run = command();
    run.args([
        "demo-args",
        "--help",
        "--disable",
        "value with spaces",
        "",
        "雪",
        "x&y",
        "--",
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut expected = b"first entry\n--help\n--disable\nvalue with spaces\n\n".to_vec();
    expected.extend("雪\nx&y\n--\n".as_bytes());
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        run.arg(std::ffi::OsString::from_vec(vec![0xff, b'!']));
        expected.extend([0xff, b'!', b'\n']);
    }
    let mut child = run.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"stdin bytes\n")
        .unwrap();
    expected.extend(b"stdin bytes\n");
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(37),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, expected);
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim(),
        "extension stderr"
    );

    // Optional builtins must not hand sensitive input to a PATH extension when absent.
    for (name, enabled) in [
        ("prepare-images", true),
        ("sheet-csv", cfg!(feature = "docs")),
        ("inspect-documents", true),
    ] {
        std::fs::copy(&binary, first.join(executable(name))).unwrap();
        let output = command().args([name, "--help"]).output().unwrap();
        assert_eq!(output.status.success(), enabled, "{name}");
        assert!(!String::from_utf8_lossy(&output.stderr).contains("extension stderr"));
    }

    let builtin = command().args(["detect", "--help"]).output().unwrap();
    assert!(builtin.status.success());
    assert!(String::from_utf8_lossy(&builtin.stdout).contains("Print the detected content kind"));
    for args in [
        &["not-on-path"][..],
        &["path/demo-args"][..],
        &["config", "typo"][..],
    ] {
        let output = command().args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("extension stderr"));
    }
    let broken = command().arg("broken").output().unwrap();
    assert_eq!(broken.status.code(), Some(126));
    assert!(broken.stdout.is_empty(), "did not try the next PATH entry");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o600)).unwrap();
        let output = command()
            .arg("demo-args")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(37));
        assert_eq!(output.stdout, b"second\n");
    }
    #[cfg(windows)]
    {
        std::fs::write(
            first.join("tokenfold-batch-only.cmd"),
            "@echo must-not-run\r\n",
        )
        .unwrap();
        let output = command().arg("batch-only").output().unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn detect_reports_router_classes_without_rewriting_input() {
    let cases: &[(&[u8], &str)] = &[
        (br#"{"records":[1,2]}"#, "json"),
        (
            br#"{"messages":[{"role":"user","content":"hi"}]}"#,
            "json_messages",
        ),
        (b"src/router.rs:12:fn detect() {}\n", "search"),
        (b"   Compiling tokenfold-core v0.6.2\n", "build_log"),
        (b"--- a/file\n+++ b/file\n@@ -1 +1 @@\n-old\n+new\n", "diff"),
        (b"<!DOCTYPE html>\n<html><p>Hi</p></html>", "html"),
        (b"| Name | Count |\n| --- | ---: |\n| one | 1 |\n", "table"),
        (b"[retrieval]\nttl_seconds = 60\n", "config"),
        (b"fn main() {\n    println!(\"hello\");\n}\n", "code:rust"),
        (
            b"We discussed the diff in our last meeting.\n+++ Next steps\n",
            "prose",
        ),
        (
            b"## main...origin/main\n M src/router.rs\n?? docs/new.md\n",
            "git_status",
        ),
        (b"GIF89a\x00\xff", "binary"),
    ];
    for (input, expected) in cases {
        let mut child = Command::new(bin())
            .arg("detect")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), *expected);
        assert!(output.stderr.is_empty());
    }
}

#[test]
fn compress_reads_stdin_and_keeps_payload_on_stdout() {
    let mut child = Command::new(bin())
        .args(["compress", "-", "--format", "text"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"hello world, this is plain text input")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, b"hello world, this is plain text input");
}

#[test]
fn json_is_the_native_default_and_folded_is_explicit_and_column_only() {
    let value = serde_json::json!({"rows":(0..20).map(|id|
        serde_json::json!({"id":id,"status_code_description":"repetitive status text that stays inline even in a column"})
    ).collect::<Vec<_>>()});
    let compact = serde_json::to_vec(&value).unwrap();
    let pretty = serde_json::to_vec_pretty(&value).unwrap();
    for raw in [&compact, &pretty] {
        let output = run_stdin(&["compress", "--format", "json", "-"], raw);
        assert!(output.status.success());
        assert!(
            output.stdout == compact,
            "default JSON must not require decoding"
        );
    }
    let output = run_stdin(
        &[
            "--enable",
            "json_value_dict",
            "compress",
            "--format",
            "json",
            "--representation",
            "folded",
            "-",
        ],
        &pretty,
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let folded: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(folded["rows"]["__tf_cols__"].is_array());
    assert_eq!(
        folded["rows"]["__tf_rows__"][0][1],
        value["rows"][0]["status_code_description"]
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("__tf_dict__"));
    let restored =
        tokenfold_core::decode(&output.stdout, tokenfold_core::DecodeFormat::Json).unwrap();
    assert_eq!(restored, compact);
}

#[test]
fn folded_keeps_unrepresentable_numbers_without_rounding() {
    let row =
        r#"{"very_long_exact_identifier":18446744073709551617,"constant_fixture_label":"same"}"#;
    let raw = format!("[{}]", [row; 20].join(","));
    let result = run_stdin(
        &[
            "compress",
            "--format",
            "json",
            "--representation",
            "folded",
            "-",
        ],
        raw.as_bytes(),
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(result.stdout, raw.as_bytes());
    let decoded = run_stdin(&["decode", "--from", "json", "-"], &result.stdout);
    assert!(decoded.status.success());
    assert!(
        decoded.stdout == raw.as_bytes(),
        "decode must not renormalize digit strings"
    );
}

#[test]
fn folded_refuses_input_with_an_ambiguous_existing_dictionary_frame() {
    let raw = serde_json::json!({
        "__tf_dict__": [],
        "__tf_data__": (0..12).map(|id|
            serde_json::json!({"id":id,"status_name_for_display":"keep the literal wrapper"})
        ).collect::<Vec<_>>()
    })
    .to_string();
    let output = run_stdin(
        &[
            "compress",
            "--format",
            "json",
            "--representation",
            "folded",
            "-",
        ],
        raw.as_bytes(),
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("frame syntax"));
}

#[test]
fn anthropic_inspect_and_simulate_only_fingerprint_safe_raw_system_prefixes() {
    let inspect = [
        "inspect",
        "-",
        "--format",
        "anthropic",
        "--fidelity",
        "lossless",
        "--receipt-format",
        "json",
    ];
    let mut text = inspect;
    text[7] = "text";
    let simulate = ["simulate", "--protocol", "anthropic_messages"];
    let prefix = r#"{ "model":"claude-sonnet-4-6", "system" : "private-canary\u0021""#;
    let digest = tokenfold_core::retrieval_store::hex_sha256(prefix.as_bytes());
    for args in [&inspect[..], &text[..], &simulate[..]] {
        for (head, suffix, safe) in [
            (prefix, "first", true),
            (prefix, "second", true),
            (r#"{"model":"claude-sonnet-4-6""#, "missing", false),
            (
                r#"{"model":"claude-sonnet-4-6","system":"private-canary","system":"other""#,
                "duplicate",
                false,
            ),
            (
                r#"{"model":"claude-sonnet-4-6","system":"sk-TESTONLY0123456789abcdefghijkl""#,
                "secret",
                false,
            ),
        ] {
            let request = format!(
                r#"{head} , "messages":[{{"role":"user","content":"suffix-canary-{suffix}"}}]}}"#
            );
            let out = run_stdin(args, request.as_bytes());
            let stdout = String::from_utf8_lossy(&out.stdout);
            for channel in [&stdout, &String::from_utf8_lossy(&out.stderr)] {
                assert!(!channel.contains("canary") && !channel.contains("TESTONLY"));
            }
            if suffix == "duplicate" && !out.status.success() {
                assert_eq!(out.status.code(), Some(2));
                assert!(stdout.is_empty());
                continue;
            }
            assert!(out.status.success(), "{args:?} {suffix}");
            if args == text {
                assert_eq!(stdout.contains(&digest), safe);
                continue;
            }
            let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            if safe {
                assert_eq!(report["stable_prefix_sha256"], digest);
                assert_eq!(report["prefix_alignment"], 1.0);
            } else {
                assert!(report.get("stable_prefix_sha256").is_none());
                assert!(report.get("prefix_alignment").is_none());
            }
        }
    }
}

#[test]
fn inspect_reports_an_anthropic_system_date_without_echoing_the_prompt() {
    let output = run_stdin(
        &[
            "inspect",
            "-",
            "--format",
            "anthropic",
            "--receipt-format",
            "json",
            "--fidelity",
            "lossless",
        ],
        br#"{ "system":"private canary snapshot 2024-02-29.", "messages":[{"role":"user","content":"Question"}] }"#,
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(receipt["cache"]["boundary_kind"], "anthropic_system");
    assert_eq!(receipt["cache"]["prefix_byte_identical"], true);
    assert_eq!(receipt["cache"]["warnings"].as_array().unwrap().len(), 1);
    // The 2.x reader already knew `cache`, but rejects unknown warning codes inside it.
    assert_eq!(receipt["cache"]["warnings"][0]["code"], "safety_downgrade");
    let typed = tokenfold_core::report::CompressionReport::parse_versioned(&output.stdout).unwrap();
    assert_eq!(
        typed.cache.unwrap().warnings[0].code,
        tokenfold_core::report::WarningCode::SafetyDowngrade
    );
    let raw = String::from_utf8_lossy(&output.stdout);
    assert!(!raw.contains("private canary") && !raw.contains("2024-02-29"));
}

#[test]
fn inspect_reports_openai_chat_system_date_without_echoing_the_prompt() {
    let output = run_stdin(
        &["inspect", "-", "--format", "openai", "--receipt-format", "json", "--fidelity", "lossless"],
        br#"{ "messages":[{"role":"system","content":"private canary snapshot 2024-02-29."}, {"role":"user","content":"Question"}] }"#,
    );
    assert!(output.status.success(), "{output:?}");
    let report =
        tokenfold_core::report::CompressionReport::parse_versioned(&output.stdout).unwrap();
    let cache = report
        .cache
        .expect("missing structured OpenAI Chat system-date assessment");
    assert_eq!(cache.boundary_kind.as_deref(), Some("openai_chat_system"));
    assert!(cache.prefix_byte_identical);
    assert_eq!(cache.warnings.len(), 1);
    assert_eq!(
        cache.warnings[0].code,
        tokenfold_core::report::WarningCode::SafetyDowngrade
    );
    let raw = String::from_utf8_lossy(&output.stdout);
    assert!(!raw.contains("private canary") && !raw.contains("2024-02-29"));
}

#[test]
fn text_receipt_includes_savings_percentage() {
    let input = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../examples/api_response.json"
    );
    let out = Command::new(bin())
        .args([
            "inspect",
            input,
            "--format",
            "json",
            "--receipt-format",
            "text",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("savings_pct: 37.9"), "stdout was: {stdout}");
}

/// Regression test for a bug an adversarial review caught: `--dry-run` routes to the same code
/// path as `inspect`, which used to hardcode `lossy: None` regardless of what the user passed,
/// silently making `--dry-run --lossy ...` preview nothing about the lossy stage at all.
/// Regression test for a real, confirmed bug: `--dry-run --lossy` (routing through `cmd_inspect`)
/// used to physically write to the retrieval store even though `inspect`/`--dry-run` is
/// documented as a side-effect-free preview -- forwarding the lossy flags into `cmd_inspect`
/// (the fix for the test above) reintroduced a real disk-write side effect that didn't exist
/// before lossy did. Uses an isolated `--config`-specified store path (not the shared
/// process-wide `XDG_DATA_HOME` from `bin()`) so this assertion can't be polluted by other tests
/// running concurrently.
/// Regression test for a real, confirmed bug: `compress --dry-run` routes to `cmd_inspect`,
/// which used to build its own overrides from scratch and hardcode `disable: []` regardless of
/// what the user actually passed to `--disable` -- a real run and its own `--dry-run` preview of
/// the SAME flags could show different active transforms, defeating the point of a preview.
#[test]
fn wrap_runs_a_command_and_compresses_its_output() {
    let out = Command::new(bin())
        .args(["wrap", "--", "git", "--version"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("git version"));
}

#[test]
fn wrap_without_a_command_is_a_clear_invalid_input_error() {
    let out = Command::new(bin()).args(["wrap"]).output().unwrap();
    assert!(!out.status.success());
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn wrap_reads_deadline_from_policy_config_and_keeps_the_child_bytes() {
    let root = unique_temp_dir("wrap_deadline");
    std::fs::create_dir(&root).unwrap();
    let input = root.join("child-output.json");
    let config = root.join("tokenfold.toml");
    let raw = br#"{ "items": [1, 2], "x": "sk-TESTONLY0123456789abcdefghijkl" }"#;
    std::fs::write(&input, raw).unwrap();
    std::fs::write(&config, "[policy]\ndeadline_ms = 0\n").unwrap();
    let out = Command::new(bin())
        .env_remove("TOKENFOLD_POLICY_DEADLINE_MS")
        .env("TOKENFOLD_ANALYTICS_ENABLED", "false")
        .args(["--json", "wrap", "--config"])
        .arg(&config)
        .args(["--", bin(), "decode", "--from", "text"])
        .arg(&input)
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", out.stderr);
    assert_eq!(
        out.stdout,
        br#"{ "items": [1, 2], "x": "[REDACTED:api_key]" }"#
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(report["bypass"]["reason"], "deadline");
    assert_eq!(report["command"]["bypass_reason"], "deadline");
}

#[test]
fn list_transforms_reports_known_canonical_ids() {
    let out = Command::new(bin())
        .args(["inspect", "--list-transforms"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    for id in [
        "secret_redaction",
        "json_minify",
        "schema_compaction",
        "log_compaction",
        "diff_compaction",
    ] {
        assert!(stdout.contains(id), "missing {id} in: {stdout}");
    }
}

#[test]
fn compressor_controls_are_shared_by_compress_inspect_and_wrap() {
    let raw = br#"{ "items": [1, 2] }"#;
    let out = run_stdin(&["compress", "--compressors", "json_minify", "-"], raw);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, br#"{"items":[1,2]}"#);
    let blocked = ["--compressors", "json_minify", "--disable", "json_minify"];
    let out = run_stdin(&[&blocked[..], &["compress", "-"]].concat(), raw);
    assert!(out.status.success(), "{:?}", out.stderr);
    assert_eq!(out.stdout, raw);
    let inspect = run_stdin(&[&blocked[..], &["inspect", "-"]].concat(), raw);
    assert!(inspect.status.success(), "{:?}", inspect.stderr);
    assert!(!String::from_utf8_lossy(&inspect.stdout).contains("json_minify"));

    let input = unique_temp_dir("wrap_compressor_controls").with_extension("json");
    std::fs::write(&input, raw).unwrap();
    let wrap = Command::new(bin())
        .env("TOKENFOLD_POLICY_DEADLINE_MS", "5000")
        .args(blocked)
        .args(["wrap", "--", bin(), "decode", "--from", "text"])
        .arg(&input)
        .output()
        .unwrap();
    std::fs::remove_file(&input).unwrap();
    assert!(wrap.status.success(), "{:?}", wrap.stderr);
    assert_eq!(wrap.stdout, raw);
}

#[test]
fn compressor_controls_distinguish_bad_flags_and_config() {
    for flags in [
        ["--compressors", "not_a_compressor"],
        ["--disable", "not_a_compressor"],
        ["--disable", "secret_redaction"],
    ] {
        let out = run_stdin(&["compress", flags[0], flags[1], "-"], b"{}");
        assert_eq!(out.status.code(), Some(2));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(flags[1]), "{stderr}");
        assert!(!stderr.contains("unexpected argument"), "{stderr}");
    }
    let config = analytics_config("[compression]\ncompressors = [\"not_a_compressor\"]\n");
    let out = run_stdin(
        &["compress", "--config", config.to_str().unwrap(), "-"],
        b"{}",
    );
    assert_eq!(out.status.code(), Some(5));
    assert!(String::from_utf8_lossy(&out.stderr).contains("unknown compressor ID"));
}

#[test]
fn compressor_controls_disable_pruning_without_writing_or_requiring_a_store() {
    let raw = br#"{ "items": [1, 2] }"#;
    let store = unique_temp_dir("disabled_pruning_store");
    for backend in ["filesystem", "memory"] {
        let config = analytics_config(&format!("[retrieval]\nbackend = {backend:?}\n"));
        let out = run_stdin(
            &[
                "compress",
                "--config",
                config.to_str().unwrap(),
                "--disable",
                "json_prune",
                "--prune",
                "--keep-ratio",
                "0.5",
                "--retrieval-store",
                store.to_str().unwrap(),
                "-",
            ],
            raw,
        );
        std::fs::remove_file(config).unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(out.stdout, br#"{"items":[1,2]}"#);
        assert!(!store.exists());
    }
}

#[test]
fn size_thresholds_keep_small_units_and_do_not_store_ineligible_pruning_inputs() {
    let raw = br#"{ "items": [1, 2] }"#;
    let config = analytics_config("[policy]\nmin_unit_tokens = 10000\n");
    let out = run_stdin(
        &["compress", "--config", config.to_str().unwrap(), "-"],
        raw,
    );
    std::fs::remove_file(config).unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, raw);

    for key in ["min_lossy_tokens", "min_items"] {
        let config = analytics_config(&format!("[policy]\n{key} = 10000\n"));
        let store = unique_temp_dir("size_gated_pruning");
        let out = run_stdin(
            &[
                "compress",
                "--config",
                config.to_str().unwrap(),
                "--prune",
                "--keep-ratio",
                "0.5",
                "--retrieval-store",
                store.to_str().unwrap(),
                "-",
            ],
            raw,
        );
        std::fs::remove_file(config).unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(out.stdout, br#"{"items":[1,2]}"#);
        assert!(!store.exists(), "{key} allowed implicit retrieval storage");
    }
}

#[test]
fn local_provider_units_return_byte_exact_cli_splices_and_receipts() {
    use tokenfold_core::pipeline::configured_estimator;
    let unit = serde_json::json!({"rows":(0..16)
        .map(|id|serde_json::json!({"id":id,"status":"repetitive fixture keeps the provider envelope exact"}))
        .collect::<Vec<_>>()})
        .to_string();
    let user = "keep/user";
    let raw = serde_json::to_string_pretty(&serde_json::json!({"messages":[
        {"role":"system","content":unit},{"role":"user","content":user}
    ]}))
    .unwrap()
    .replace("keep/user", r"keep\/user");
    let config = analytics_config("[policy]\ncompress_system = true\n");
    let out = run_stdin(
        &[
            "--json",
            "compress",
            "--representation",
            "folded",
            "--config",
            config.to_str().unwrap(),
            "-",
        ],
        raw.as_bytes(),
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let changed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let replacement = changed["messages"][0]["content"].as_str().unwrap();
    assert!(replacement.len() < unit.len());
    let expected = raw.replacen(
        &serde_json::to_string(&unit).unwrap(),
        &serde_json::to_string(replacement).unwrap(),
        1,
    );
    assert_eq!(out.stdout, expected.as_bytes());
    let report: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(report["schema_version"], "2.2");
    let row = &report["units"][0];
    assert_eq!(row["path"], "/messages/0/content");
    assert_eq!(row["role"], "system");
    assert_eq!(row["lossless_proof"], "json_roundtrip");
    assert_eq!(
        report["compressed_tokens"].as_u64().unwrap() as usize,
        configured_estimator().count_bytes(&out.stdout)
    );
    let unmet = run_stdin(
        &[
            "--json",
            "compress",
            "--config",
            config.to_str().unwrap(),
            "--target-tokens",
            "1",
            "--require-target",
            "-",
        ],
        raw.as_bytes(),
    );
    std::fs::remove_file(config).unwrap();
    assert_eq!(unmet.status.code(), Some(7));
    assert!(unmet.stdout.is_empty());
}

#[test]
fn local_provider_units_require_trusted_config_for_cli_inspect_opt_in() {
    let root = unique_temp_dir("role-policy-config");
    std::fs::create_dir(&root).unwrap();
    let config = root.join("tokenfold.toml");
    std::fs::write(&config, "[policy]\ncompress_system = true\n").unwrap();
    let unit = serde_json::json!({"rows":(0..16).map(|id|
        serde_json::json!({"id":id,"status":"repetitive instruction data for a local fixture"})
    ).collect::<Vec<_>>()} )
    .to_string();
    let input = root.join("messages.json");
    std::fs::write(
        &input,
        serde_json::json!({"messages":[{"role":"system","content":unit}]}).to_string(),
    )
    .unwrap();
    for explicit in [false, true] {
        let mut cmd = Command::new(bin());
        cmd.current_dir(&root)
            .env_remove("TOKENFOLD_CONFIG")
            .args(["--json", "inspect"])
            .arg(&input);
        if explicit {
            cmd.arg("--config").arg(&config);
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["schema_version"], "2.2");
        assert_eq!(report["units"].is_array(), explicit);
    }
    std::fs::remove_file(config).unwrap();
    std::fs::remove_file(input).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn provider_output_reserve_uses_the_host_model_context_and_keeps_narrower_targets() {
    use tokenfold_core::token_estimator::{TiktokenEstimator, TokenEstimator};

    let root = unique_temp_dir("model-reserve");
    std::fs::create_dir(&root).unwrap();
    let config = root.join("tokenfold.toml");
    let model_file = root.join("models.toml");
    let input = root.join("request.json");
    std::fs::write(&config, "[policy]\nreserve_output_tokens = 54\n").unwrap();
    std::fs::write(
        &model_file,
        r#"
[models."local-chat"]
provider = "openai"
tokenizer = "cl100k_base"
is_exact = false
context_tokens = 60
max_output_tokens = 32
"#,
    )
    .unwrap();
    let counter = TiktokenEstimator::cl100k_base().unwrap();
    for (model, explicit, expected, status) in [
        ("local-chat", Some(80), Some(6), "best_effort"),
        ("local-chat", Some(4), Some(4), "best_effort"),
        ("local-chat-missing", None, None, "not_requested"),
    ] {
        std::fs::write(&input, serde_json::json!({
            "model":model,"messages":[{"role":"system","content":"These words stay protected even when a target is too small for them."}]
        }).to_string()).unwrap();
        let mut cmd = Command::new(bin());
        cmd.env("TOKENFOLD_CONFIG_DIR", &root)
            .env_remove("TOKENFOLD_COMPRESSION_TARGET_TOKENS")
            .args(["--json", "inspect", "--config"])
            .arg(&config)
            .arg(&input);
        if let Some(target) = explicit {
            cmd.arg("--target-tokens").arg(target.to_string());
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        if model == "local-chat" {
            let bytes = std::fs::read(&input).unwrap();
            let expected = counter.count_bytes(&bytes);
            assert_ne!(
                expected,
                tokenfold_core::pipeline::configured_estimator().count_bytes(&bytes)
            );
            assert_eq!(report["estimator"]["model"], "cl100k_base");
            assert_eq!(report["estimator"]["is_exact"], false);
            assert_eq!(report["original_tokens"], expected);
            assert_eq!(report["budget"]["achieved_tokens"], expected);
        }
        assert_eq!(
            report["budget"]["target_tokens"],
            serde_json::json!(expected)
        );
        assert_eq!(report["budget"]["status"], status);
    }
    let unit = serde_json::json!({"rows":(0..24).map(|id|
        serde_json::json!({"id":id,"hint":"こんにちは世界、保留中。 error status and details"})
    ).collect::<Vec<_>>()})
    .to_string();
    let minimum = counter.count_bytes(unit.as_bytes());
    assert!(
        tokenfold_core::pipeline::configured_estimator().count_bytes(unit.as_bytes()) < minimum
    );
    std::fs::write(
        &config,
        format!("[policy]\ncompress_system = true\nmin_unit_tokens = {minimum}\n"),
    )
    .unwrap();
    let payload =
        serde_json::json!({"model":"local-chat","messages":[{"role":"system","content":unit}]})
            .to_string();
    std::fs::write(&input, &payload).unwrap();
    let out = Command::new(bin())
        .env("TOKENFOLD_CONFIG_DIR", &root)
        .env_remove("TOKENFOLD_COMPRESSION_TARGET_TOKENS")
        .args([
            "--json",
            "compress",
            "--representation",
            "folded",
            "--config",
        ])
        .arg(&config)
        .arg(&input)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    let body: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let wire = serde_json::to_vec(&body["messages"][0]["content"]).unwrap();
    assert!(body["messages"][0]["content"].as_str().unwrap().len() < unit.len());
    assert_eq!(report["estimator"]["model"], "cl100k_base");
    assert_eq!(report["estimator"]["is_exact"], false);
    assert_eq!(
        report["original_tokens"],
        counter.count_bytes(payload.as_bytes())
    );
    assert_eq!(
        report["compressed_tokens"],
        counter.count_bytes(&out.stdout)
    );
    assert_eq!(
        report["units"][0]["tokens_after"],
        counter.count_bytes(&wire)
    );
    assert_eq!(
        report["units"][0]["tokens_before"],
        counter.count_bytes(&serde_json::to_vec(&unit).unwrap())
    );
    for path in [config, model_file, input] {
        std::fs::remove_file(path).unwrap();
    }
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn init_with_no_supported_host_is_a_clear_non_success() {
    let out = Command::new(bin())
        .args(["init", "--agent", "made-up-host"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("not a supported host"),
        "stderr was: {stderr}"
    );
}

#[test]
fn init_and_uninit_claude_code_merge_project_mcp_config() {
    let dir = unique_temp_dir("claude_mcp_init");
    std::fs::create_dir_all(&dir).unwrap();
    let before = b"{\r\n  \"mcpServers\" : {\"existing\": {\"command\":\"existing\"}}, \"keep\": true\r\n}\r\n";
    std::fs::write(dir.join(".mcp.json"), before).unwrap();

    let init = Command::new(bin())
        .current_dir(&dir)
        .env("TOKENFOLD_DATA_DIR", dir.join("test-data"))
        .args(["init", "--agent", "claude-code"])
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    let configured: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join(".mcp.json")).unwrap()).unwrap();
    assert_eq!(configured["keep"], true);
    assert_eq!(configured["mcpServers"]["existing"]["command"], "existing");
    assert_eq!(
        configured["mcpServers"]["tokenfold"]["command"],
        "tokenfold"
    );
    assert_eq!(
        configured["mcpServers"]["tokenfold"]["args"],
        serde_json::json!(["mcp", "serve"])
    );

    let uninit = Command::new(bin())
        .current_dir(&dir)
        .env("TOKENFOLD_DATA_DIR", dir.join("test-data"))
        .args(["uninit", "--agent", "claude"])
        .output()
        .unwrap();
    assert!(uninit.status.success());
    let configured: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join(".mcp.json")).unwrap()).unwrap();
    assert!(configured["mcpServers"].get("tokenfold").is_none());
    assert_eq!(configured["mcpServers"]["existing"]["command"], "existing");
    assert_eq!(std::fs::read(dir.join(".mcp.json")).unwrap(), before);
}

fn run_agent_config(dir: &std::path::Path, verb: &str, extra: &[&str]) -> std::process::Output {
    Command::new(bin())
        .current_dir(dir)
        .env("TOKENFOLD_DATA_DIR", dir.join("test-data"))
        .args([verb, "--agent", "claude-code"])
        .args(extra)
        .output()
        .unwrap()
}

#[test]
fn serena_companion_is_explicit_owned_and_reversible() {
    use std::fs;

    let dir = unique_temp_dir("serena_mcp");
    fs::create_dir(&dir).unwrap();
    let path = dir.join(".mcp.json");
    let data = dir.join("test-data");
    let init = |extra: &[&str]| {
        Command::new(bin())
            .current_dir(&dir)
            .env("TOKENFOLD_DATA_DIR", &data)
            .env("PATH", dir.join("no-executables"))
            .args(["init", "--companion-mcp", "serena", "--json"])
            .args(extra)
            .output()
            .unwrap()
    };
    let undo = || run_agent_config(&dir, "uninit", &[]);
    assert!(
        !Command::new(bin())
            .current_dir(&dir)
            .arg("init")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(!init(&["--output-hook"]).status.success());
    assert!(
        !run_agent_config(&dir, "init", &["--companion-mcp", "custom"])
            .status
            .success()
    );
    let preview = init(&["--dry-run"]);
    assert!(preview.status.success(), "{preview:?}");
    let plan: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(
        plan["changes"],
        serde_json::json!(["+ mcpServers.tokenfold", "+ mcpServers.serena"])
    );
    assert!(!path.exists() && !data.exists());

    let foreign = br#"{"mcpServers":{"serena":{"command":"custom"}}}"#;
    fs::write(&path, foreign).unwrap();
    assert!(!init(&[]).status.success());
    assert_eq!(fs::read(&path).unwrap(), foreign);

    let original = "{\r\n  \"mcpServers\":{\"other\":{\"command\":\"keep\"}}\r\n}\r\n";
    fs::write(&path, original).unwrap();
    let installed = init(&[]);
    assert!(installed.status.success(), "{installed:?}");
    let bytes = fs::read_to_string(&path).unwrap();
    let doc: serde_json::Value = serde_json::from_str(&bytes).unwrap();
    let servers = &doc["mcpServers"];
    assert_eq!(servers["tokenfold"]["command"], "tokenfold");
    assert_eq!(servers["serena"]["command"], "serena");
    assert_eq!(
        servers["serena"]["args"],
        serde_json::json!([
            "start-mcp-server",
            "--context",
            "claude-code",
            "--project-from-cwd"
        ])
    );
    let state = fs::read_dir(data.join("agent-config"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let manifest = state.join("install.json");
    let journal: serde_json::Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    assert_eq!(journal["companion_mcp"], "serena");
    assert!(!run_agent_config(&dir, "init", &[]).status.success());
    let repeat = init(&[]);
    assert!(repeat.status.success(), "{repeat:?}");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&repeat.stdout).unwrap()["changes"],
        serde_json::json!([])
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), bytes);

    for value in ["start-mcp-server", "serve"] {
        let edited = bytes.replace(&format!("\"{value}\""), "\"edited\"");
        assert_ne!(edited, bytes);
        fs::write(&path, &edited).unwrap();
        assert!(!undo().status.success());
        assert_eq!(fs::read_to_string(&path).unwrap(), edited);
        assert!(manifest.exists());
    }
    fs::write(&path, &bytes).unwrap();
    assert!(undo().status.success());
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    assert!(!manifest.exists());

    let jsonc = "{ /* note */ \"mcpServers\":{\"other\":{},}, \"keep\": true, }";
    fs::write(&path, jsonc).unwrap();
    assert!(init(&[]).status.success());
    let edited = fs::read_to_string(&path).unwrap().replace("true", "false");
    fs::write(&path, edited).unwrap();
    assert!(undo().status.success());
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        jsonc.replace("true", "false")
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn claude_config_undo_removes_only_an_unchanged_generated_file() {
    let dir = unique_temp_dir("claude_absent_mcp");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join(".mcp.json");
    let preview = run_agent_config(&dir, "init", &["--dry-run", "--json"]);
    assert!(preview.status.success(), "{preview:?}");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    assert!(run_agent_config(&dir, "init", &[]).status.success());
    let installed = std::fs::read(&path).unwrap();
    let stage = dir.join(".mcp.json.tokenfold-stage");
    std::fs::hard_link(&path, &stage).unwrap();
    assert!(run_agent_config(&dir, "init", &[]).status.success());
    assert_eq!(std::fs::read(&path).unwrap(), installed);
    assert!(!stage.exists());
    assert!(run_agent_config(&dir, "uninit", &[]).status.success());
    assert!(!path.exists());
}

#[test]
fn claude_config_keeps_jsonc_and_unrelated_changes_byte_exact() {
    let dir = unique_temp_dir("claude_jsonc_mcp");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join(".mcp.json");
    let before = "{\r\n /* keep comment */ \"mcpServers\": {\"existing\": {\"command\":\"existing\"},},\r\n \"keep\": 10, // untouched\r\n}\r\n";
    std::fs::write(&path, before).unwrap();
    let apply = run_agent_config(&dir, "init", &[]);
    assert!(apply.status.success(), "{apply:?}");
    let applied = std::fs::read_to_string(&path).unwrap();
    assert!(applied.contains("/* keep comment */") && applied.contains("// untouched"));
    assert!(applied.contains("\"tokenfold\""));
    std::fs::write(&path, applied.replace("\"keep\": 10", "\"keep\": 12")).unwrap();
    let undo = run_agent_config(&dir, "uninit", &[]);
    assert!(undo.status.success(), "{undo:?}");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        before.replace("\"keep\": 10", "\"keep\": 12")
    );
}

#[test]
fn claude_config_never_overwrites_or_removes_foreign_and_edited_entries() {
    let dir = unique_temp_dir("claude_foreign_mcp");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join(".mcp.json");
    let foreign = br#"{"mcpServers":{"tokenfold":{"command":"not-owned"}}}"#;
    std::fs::write(&path, foreign).unwrap();
    for verb in ["init", "uninit"] {
        let output = run_agent_config(&dir, verb, &[]);
        assert_eq!(output.status.code(), Some(5), "{output:?}");
        assert_eq!(std::fs::read(&path).unwrap(), foreign);
    }
    std::fs::write(&path, b"{}").unwrap();
    assert!(run_agent_config(&dir, "init", &[]).status.success());
    let edited = br#"{"mcpServers":{"tokenfold":{"command":"custom-user-edit"}}}"#;
    std::fs::write(&path, edited).unwrap();
    assert_eq!(run_agent_config(&dir, "uninit", &[]).status.code(), Some(5));
    assert_eq!(std::fs::read(&path).unwrap(), edited);
}

#[test]
fn claude_config_uninit_keeps_backup_when_installed_target_is_missing() {
    let dir = unique_temp_dir("claude_missing_mcp");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join(".mcp.json");
    let before = b"{\r\n  /* original settings */ \"keep\" : true\r\n}\r\n";
    std::fs::write(&path, before).unwrap();
    assert!(run_agent_config(&dir, "init", &[]).status.success());
    let installed = std::fs::read(&path).unwrap();
    let state = std::fs::read_dir(dir.join("test-data/agent-config"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let backup = state.join("original");
    let journal = state.join("install.json");
    let manifest = std::fs::read(&journal).unwrap();
    assert_eq!(std::fs::read(&backup).unwrap(), before);

    std::fs::remove_file(&path).unwrap();
    let undo = run_agent_config(&dir, "uninit", &[]);
    assert_eq!(undo.status.code(), Some(5), "{undo:?}");
    assert!(!path.exists());
    assert_eq!(std::fs::read(&backup).unwrap(), before);
    assert_eq!(std::fs::read(&journal).unwrap(), manifest);

    std::fs::write(&path, installed).unwrap();
    let undo = run_agent_config(&dir, "uninit", &[]);
    assert!(undo.status.success(), "{undo:?}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(!backup.exists());
    assert!(!journal.exists());
}

#[test]
fn claude_config_recovers_interrupted_install_and_undo_from_disk() {
    let dir = unique_temp_dir("claude_config_recovery");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join(".mcp.json");
    let before = b"\xef\xbb\xbf{  \"keep\" : true }\r\n";
    std::fs::write(&path, before).unwrap();
    assert!(run_agent_config(&dir, "init", &[]).status.success());
    let applied = std::fs::read(&path).unwrap();
    assert!(applied.starts_with(b"\xef\xbb\xbf"));
    let root = dir.join("test-data/agent-config");
    let state = std::fs::read_dir(&root)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let journal = state.join("install.json");
    let backup = state.join("original");
    let scratch = dir.join(".mcp.json.tokenfold-stage");
    assert_eq!(std::fs::read(&backup).unwrap(), before);

    // Recreate the durable prefix left after the manifest, before publishing the config.
    std::fs::write(&path, before).unwrap();
    std::fs::remove_file(&backup).unwrap();
    std::fs::write(backup.with_extension("stage"), b"interrupted backup").unwrap();
    std::fs::write(&scratch, b"interrupted install").unwrap();
    let preview = run_agent_config(&dir, "init", &["--dry-run", "--json"]);
    assert!(preview.status.success(), "{preview:?}");
    let report: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(
        report["changes"],
        serde_json::json!(["+ mcpServers.tokenfold"])
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(!backup.exists());
    assert_eq!(std::fs::read(&scratch).unwrap(), b"interrupted install");
    assert_eq!(
        std::fs::read(backup.with_extension("stage")).unwrap(),
        b"interrupted backup"
    );
    let resumed = run_agent_config(&dir, "init", &[]);
    assert!(resumed.status.success(), "{resumed:?}");
    assert_eq!(std::fs::read(&path).unwrap(), applied);
    assert_eq!(std::fs::read(&backup).unwrap(), before);
    assert!(!scratch.exists());
    assert!(!backup.with_extension("stage").exists());

    // Recreate a rollback that published the original but stopped before final cleanup.
    std::fs::write(&path, before).unwrap();
    std::fs::write(&scratch, b"leftover stage").unwrap();
    let undo = Command::new(bin())
        .current_dir(&dir)
        .env("TOKENFOLD_DATA_DIR", dir.join("test-data"))
        .args(["uninit", "--all"])
        .output()
        .unwrap();
    assert!(undo.status.success(), "{undo:?}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(!journal.exists() && !backup.exists() && !scratch.exists());
}

#[test]
fn claude_config_preview_does_not_expose_config_bytes_or_create_state() {
    let dir = unique_temp_dir("claude_private_preview");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join(".mcp.json");
    let before =
        br#"{"mcpServers":{"other":{"env":{"API_KEY":"synthetic-private-preview-canary"}}}}"#;
    std::fs::write(&path, before).unwrap();
    let preview = run_agent_config(&dir, "init", &["--dry-run", "--json"]);
    assert!(preview.status.success(), "{preview:?}");
    let text = String::from_utf8(preview.stdout).unwrap();
    assert!(!text.contains("synthetic-private-preview-canary"));
    let report: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        report["changes"],
        serde_json::json!(["+ mcpServers.tokenfold"])
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(!dir.join("test-data").exists());
}

#[test]
fn claude_config_preview_refuses_an_unowned_staging_file() {
    let dir = unique_temp_dir("claude_unowned_preview_stage");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join(".mcp.json");
    let stage = dir.join(".mcp.json.tokenfold-stage");
    let original = br#"{"keep":"synthetic-private-preview-canary"}"#;
    let foreign = b"unowned staging bytes";
    std::fs::write(&path, original).unwrap();
    std::fs::write(&stage, foreign).unwrap();

    let preview = run_agent_config(&dir, "init", &["--dry-run", "--json"]);
    assert_eq!(preview.status.code(), Some(5), "{preview:?}");
    assert!(preview.stdout.is_empty());
    assert!(!dir.join("test-data").exists());
    let applied = run_agent_config(&dir, "init", &["--json"]);
    assert_eq!(applied.status.code(), Some(5), "{applied:?}");
    assert_eq!(preview.stderr, applied.stderr);
    let diagnostic = String::from_utf8_lossy(&preview.stderr);
    assert!(diagnostic.contains("unrecognized MCP transaction files"));
    assert!(!diagnostic.contains("synthetic-private-preview-canary"));
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert_eq!(std::fs::read(&stage).unwrap(), foreign);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn claude_config_preview_refuses_a_mismatched_recovery_backup() {
    let dir = unique_temp_dir("claude_mismatched_preview_backup");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join(".mcp.json");
    let original = br#"{"keep":"synthetic-private-preview-canary"}"#;
    std::fs::write(&path, original).unwrap();
    assert!(run_agent_config(&dir, "init", &[]).status.success());
    let state = std::fs::read_dir(dir.join("test-data/agent-config"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let journal = state.join("install.json");
    let manifest = std::fs::read(&journal).unwrap();
    let backup = state.join("original");
    let foreign = b"synthetic-private-backup-canary";
    std::fs::write(&path, original).unwrap();
    std::fs::write(&backup, foreign).unwrap();

    let preview = run_agent_config(&dir, "init", &["--dry-run", "--json"]);
    assert_eq!(preview.status.code(), Some(5), "{preview:?}");
    assert!(preview.stdout.is_empty());
    let applied = run_agent_config(&dir, "init", &["--json"]);
    assert_eq!(applied.status.code(), Some(5), "{applied:?}");
    assert_eq!(preview.stderr, applied.stderr);
    let diagnostic = String::from_utf8_lossy(&preview.stderr);
    assert!(diagnostic.contains("MCP backup does not match the original"));
    assert!(!diagnostic.contains("synthetic-private-"));
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert_eq!(std::fs::read(&backup).unwrap(), foreign);
    assert_eq!(std::fs::read(&journal).unwrap(), manifest);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn claude_config_preview_refuses_an_unexpected_backup_for_an_absent_original() {
    let dir = unique_temp_dir("claude_absent_preview_backup");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join(".mcp.json");
    assert!(run_agent_config(&dir, "init", &[]).status.success());
    let state = std::fs::read_dir(dir.join("test-data/agent-config"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let journal = state.join("install.json");
    let manifest = std::fs::read(&journal).unwrap();
    let backup = state.join("original");
    assert!(!backup.exists());
    std::fs::remove_file(&path).unwrap();
    let foreign = b"synthetic-private-unexpected-backup-canary";
    std::fs::write(&backup, foreign).unwrap();

    let preview = run_agent_config(&dir, "init", &["--dry-run", "--json"]);
    assert!(!path.exists());
    let applied = run_agent_config(&dir, "init", &["--json"]);
    assert_eq!(
        (preview.status.code(), applied.status.code()),
        (Some(5), Some(5)),
        "preview: {preview:?}; apply: {applied:?}"
    );
    assert!(preview.stdout.is_empty());
    assert_eq!(preview.stderr, applied.stderr);
    let diagnostic = String::from_utf8_lossy(&preview.stderr);
    assert!(diagnostic.contains("MCP backup does not match the original"));
    assert!(!diagnostic.contains("synthetic-private-"));
    assert!(!path.exists());
    assert_eq!(std::fs::read(&backup).unwrap(), foreign);
    assert_eq!(std::fs::read(&journal).unwrap(), manifest);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn claude_config_preview_refuses_a_nonregular_lock_path() {
    let dir = unique_temp_dir("claude_invalid_preview_lock");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join(".mcp.json");
    assert!(run_agent_config(&dir, "init", &[]).status.success());
    let installed = std::fs::read(&path).unwrap();
    let state = std::fs::read_dir(dir.join("test-data/agent-config"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let lock = state.join("lock");
    std::fs::remove_file(&lock).unwrap();
    std::fs::create_dir(&lock).unwrap();
    let foreign = lock.join("keep");
    std::fs::write(&foreign, b"not a lock").unwrap();

    let preview = run_agent_config(&dir, "init", &["--dry-run", "--json"]);
    assert_eq!(preview.status.code(), Some(5), "{preview:?}");
    assert!(preview.stdout.is_empty());
    let applied = run_agent_config(&dir, "init", &["--json"]);
    assert_eq!(applied.status.code(), Some(5), "{applied:?}");
    assert_eq!(preview.stderr, applied.stderr);
    assert!(String::from_utf8_lossy(&preview.stderr).contains("must be regular files"));
    assert_eq!(std::fs::read(&path).unwrap(), installed);
    assert_eq!(std::fs::read(&foreign).unwrap(), b"not a lock");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn claude_config_preview_and_install_refuse_an_oversized_result() {
    let dir = unique_temp_dir("claude_oversized_mcp_preview");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join(".mcp.json");
    let mut before = b"{}".to_vec();
    // The original fits exactly, and inserting the MCP entry retains all existing bytes.
    before.resize(4 * 1024 * 1024, b' ');
    std::fs::write(&path, &before).unwrap();

    let preview = run_agent_config(&dir, "init", &["--dry-run", "--json"]);
    assert_eq!(preview.status.code(), Some(5), "{preview:?}");
    assert!(preview.stdout.is_empty(), "{preview:?}");
    assert!(String::from_utf8_lossy(&preview.stderr).contains("would exceed the size limit"));
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    assert_eq!(std::fs::read(&path).unwrap(), before);

    let applied = run_agent_config(&dir, "init", &[]);
    assert_eq!(applied.status.code(), Some(5), "{applied:?}");
    assert!(String::from_utf8_lossy(&applied.stderr).contains("would exceed the size limit"));
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn claude_config_rejects_ambiguous_members_and_invalid_jsonc() {
    let dir = unique_temp_dir("claude_invalid_jsonc");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join(".mcp.json");
    for before in [
        br#"{"mcpServers":{},"mcpSer\u0076ers":{}}"#.as_slice(),
        br#"{"mcpServers":{"tokenfold":{},"tokenfol\u0064":{}}}"#,
        br#"{"keep":[,]}"#,
        br#"{"keep":true} /* unfinished"#,
    ] {
        std::fs::write(&path, before).unwrap();
        let output = run_agent_config(&dir, "init", &[]);
        assert_eq!(output.status.code(), Some(5), "{output:?}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

#[test]
fn init_claude_code_dry_run_does_not_write_a_config() {
    let dir = unique_temp_dir("claude_mcp_init_dry_run");
    std::fs::create_dir_all(&dir).unwrap();

    let output = Command::new(bin())
        .current_dir(&dir)
        .args(["init", "--agent", "claude-code", "--dry-run"])
        .output()
        .unwrap();

    assert!(output.status.success());
    assert!(!dir.join(".mcp.json").exists());
}

#[test]
fn init_claude_code_rejects_an_invalid_existing_config() {
    let dir = unique_temp_dir("claude_mcp_init_invalid");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(".mcp.json"), b"[]").unwrap();

    let output = Command::new(bin())
        .current_dir(&dir)
        .args(["init", "--agent", "claude-code"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(5));
    assert!(String::from_utf8_lossy(&output.stderr).contains("root must be a JSON object"));
    assert_eq!(std::fs::read(dir.join(".mcp.json")).unwrap(), b"[]");
}

#[test]
fn doctor_all_checks_owned_drift_and_codex_leftovers_without_repair_or_disclosure() {
    let dir = unique_temp_dir("routing_doctor");
    std::fs::create_dir(&dir).unwrap();
    assert!(run_agent_config(&dir, "init", &[]).status.success());
    let codex = dir.join("config.toml");
    let saved = b"model_provider = 'tokenfold'\n[model_providers.tokenfold]\nbase_url = 'https://private-doctor.invalid'\n";
    std::fs::write(&codex, saved).unwrap();
    let run = |args: &[&str]| {
        let output = Command::new(bin())
            .current_dir(&dir)
            .env("TOKENFOLD_CONFIG_DIR", dir.join("config"))
            .env_remove("TOKENFOLD_CONFIG")
            .env("TOKENFOLD_DATA_DIR", dir.join("test-data"))
            .env("CODEX_HOME", &dir)
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9898")
            .env_remove("OPENAI_BASE_URL")
            .env_remove("CLAUDE_CODE_USE_ANTHROPIC_AWS")
            .env_remove("CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD")
            .env_remove("CLAUDE_CODE_USE_BEDROCK")
            .env_remove("CLAUDE_CODE_USE_VERTEX")
            .env_remove("CLAUDE_CODE_USE_FOUNDRY")
            .env_remove("CLAUDE_CODE_USE_MANTLE")
            .arg("doctor")
            .args(args)
            .output()
            .unwrap();
        for bytes in [&output.stdout, &output.stderr] {
            assert!(!String::from_utf8_lossy(bytes).contains("private-doctor"));
        }
        output
    };
    let all = run(&["--all", "--json"]);
    assert!(all.status.success(), "{all:?}");
    let report: serde_json::Value = serde_json::from_slice(&all.stdout).unwrap();
    let agents = report["agents"].as_array().unwrap();
    assert_eq!(agents.len(), 2);
    assert_eq!(agents[0]["status"], "managed");
    assert_eq!(agents[0]["base_url"], "http://127.0.0.1:9898");
    assert_eq!(agents[0]["verified_proxy"], false);
    assert_eq!(agents[1]["provider_leftover"], true);
    assert_eq!(agents[1]["drift"], true);
    assert!(agents[1]["base_url"].is_null());
    let mcp = dir.join(".mcp.json");
    std::fs::write(&mcp, b"{}").unwrap();
    let single = run(&["--agent", "claude", "--json"]);
    let status: serde_json::Value = serde_json::from_slice(&single.stdout).unwrap();
    assert_eq!(status["agent"]["drift"], true);
    assert_eq!(status["agent"]["configured"], false);
    let text = run(&["--agent", "codex"]);
    assert!(
        String::from_utf8(text.stdout)
            .unwrap()
            .contains("provider leftover: true")
    );
    assert_eq!(run(&["--agent", "codex", "--all"]).status.code(), Some(2));
    assert_eq!(std::fs::read(codex).unwrap(), saved);
    assert_eq!(std::fs::read(mcp).unwrap(), b"{}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn doctor_store_warns_about_separate_paths_without_disclosing_them() {
    let root = unique_temp_dir("doctor_store");
    let proxy = root.join("store-canary-proxy");
    let stdio = root.join("store-canary-stdio");
    let out = Command::new(bin())
        .args(["doctor", "--json"])
        .env("TOKENFOLD_DATA_DIR", root.join("data"))
        .env("TOKENFOLD_CONFIG_DIR", root.join("config"))
        .env_remove("TOKENFOLD_CONFIG")
        .env_remove("TOKENFOLD_PROXY_CONFIG")
        .env("TOKENFOLD_PROXY_RETRIEVAL_STORE_PATH", &proxy)
        .env("TOKENFOLD_RETRIEVAL_STORE_PATH", &stdio)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        value["mcp_store"],
        serde_json::json!({"status":"mismatch","reason":"different_paths"})
    );
    for bytes in [&out.stdout, &out.stderr] {
        assert!(!String::from_utf8_lossy(bytes).contains("store-canary"));
    }
    assert!(!proxy.exists() && !stdio.exists());
}

#[test]
fn doctor_reports_estimator_and_config_status() {
    let out = Command::new(bin())
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(value["estimator"]["tiktoken_available"].is_boolean());
}

#[test]
fn doctor_reports_shared_data_dir_failure_without_disclosing_the_path() {
    let root = unique_temp_dir("doctor_root_private_canary");
    std::fs::create_dir(&root).unwrap();
    let data = root.join("private-data-root-is-a-file");
    std::fs::write(&data, b"unchanged").unwrap();
    let out = Command::new(bin())
        .current_dir(&root)
        .env("TOKENFOLD_DATA_DIR", &data)
        .env("TOKENFOLD_CONFIG_DIR", &root)
        .env_remove("TOKENFOLD_CONFIG")
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(value["estimator"]["tiktoken_available"].is_boolean());
    assert!(value["proxies"].is_array());
    assert!(value["rtk"].is_object());
    assert_eq!(
        value["local"]["checks"]["data_dir"],
        serde_json::json!({"status":"failed","reason":"not_directory"}),
    );
    assert!(
        !value["local"]
            .to_string()
            .contains("private-data-root-is-a-file")
    );
    assert_eq!(std::fs::read(&data).unwrap(), b"unchanged");
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
    std::fs::remove_file(data).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn doctor_does_not_take_probe_paths_from_auto_discovered_project_config() {
    let root = unique_temp_dir("doctor_trusted_probe_paths");
    let project = root.join("project");
    let host = root.join("host");
    let store = host.join("store");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::create_dir(&project).unwrap();
    let project_store = project.join("private-project-store-canary");
    let project_ledger = project.join("private-project-ledger-canary.db");
    let trusted_ledger = host.join("trusted.db");
    std::fs::write(&project_store, b"do not probe this path").unwrap();
    std::fs::write(project_ledger.with_extension("db.lock"), b"do not lock").unwrap();
    let project_config = project.join("tokenfold.toml");
    std::fs::write(
        &project_config,
        format!("[retrieval]\nstore_path = {project_store:?}\n[analytics]\nledger_db = {project_ledger:?}\n"),
    ).unwrap();
    std::fs::write(
        host.join("config.toml"),
        format!(
            "[retrieval]\nstore_path = {store:?}\n[analytics]\nledger_db = {trusted_ledger:?}\n"
        ),
    )
    .unwrap();
    let doctor = |explicit, ledger: Option<&str>| {
        let mut child = Command::new(bin());
        child
            .current_dir(&project)
            .env("TOKENFOLD_CONFIG_DIR", &host)
            .env("TOKENFOLD_DATA_DIR", &host)
            .env_remove("TOKENFOLD_CONFIG")
            .env_remove("TOKENFOLD_RETRIEVAL_BACKEND")
            .env_remove("TOKENFOLD_RETRIEVAL_STORE_PATH")
            .env_remove("TOKENFOLD_ANALYTICS_LEDGER_DB");
        if explicit {
            child.arg("--config").arg(&project_config);
        }
        if let Some(ledger) = ledger {
            child.env("TOKENFOLD_ANALYTICS_LEDGER_DB", ledger);
        }
        let out = child.args(["doctor", "--json"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let discovered = doctor(false, None);
    assert_eq!(discovered["config_path"], "tokenfold.toml");
    assert_eq!(
        discovered["local"]["checks"]["store"],
        serde_json::json!({"status":"ok"})
    );
    assert_eq!(
        discovered["local"]["checks"]["ledger_lock"],
        serde_json::json!({"status":"not_run","reason":"not_created"})
    );
    assert!(!discovered["local"].to_string().contains("private-project"));

    let selected = doctor(true, None);
    assert_eq!(
        selected["local"]["checks"]["store"],
        serde_json::json!({"status":"failed","reason":"not_directory"})
    );
    assert_eq!(
        selected["local"]["checks"]["ledger_lock"],
        serde_json::json!({"status":"ok"})
    );
    let relative = doctor(false, Some("private-project-ledger-canary.db"));
    assert_eq!(
        relative["local"]["checks"]["ledger_lock"],
        serde_json::json!({"status":"not_run","reason":"path_unavailable"})
    );
    assert_eq!(
        std::fs::read(project_ledger.with_extension("db.lock")).unwrap(),
        b"do not lock"
    );
    assert_eq!(std::fs::read_dir(&store).unwrap().count(), 0);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn doctor_discovers_only_verified_local_proxies() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let root = unique_temp_dir("doctor_registry");
    std::fs::create_dir(&root).unwrap();
    let data = root.join("data");
    let run = |args: &[&str]| {
        let out = Command::new(bin())
            .current_dir(&root)
            .env("TOKENFOLD_CONFIG_DIR", &root)
            .env_remove("TOKENFOLD_CONFIG")
            .env("TOKENFOLD_DATA_DIR", &data)
            .env("HTTP_PROXY", "http://127.0.0.1:1")
            .env("http_proxy", "http://127.0.0.1:1")
            .env("NO_PROXY", "")
            .env("no_proxy", "")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(!String::from_utf8_lossy(&out.stderr).contains("private-doctor-"));
        out.stdout
    };
    let doctor =
        || serde_json::from_slice::<serde_json::Value>(&run(&["doctor", "--json"])).unwrap();
    let dashboard =
        || serde_json::from_slice::<serde_json::Value>(&run(&["dashboard", "--json"])).unwrap();
    let empty = doctor();
    assert_eq!(dashboard(), serde_json::json!([]));
    assert!(!data.exists());

    let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
    let addr = server.server_addr().to_ip().unwrap();
    let mut record = serde_json::json!({
        "service": "tokenfold-proxy", "version": "0.0.0-private-doctor-version",
        "preset": "balanced", "pid": std::process::id(),
        "instance_id": "private-doctor-instance", "upstream_sha256": "private-doctor-digest",
        "registered": true, "reusable": false,
    });
    let mut health = record.clone();
    health["upstream"] = serde_json::json!("private-doctor-upstream");
    let enabled = Arc::new(AtomicBool::new(false));
    let advertised = Arc::clone(&enabled);
    let serve = Arc::clone(&server);
    let responder = std::thread::spawn(move || {
        let mut probes = 0;
        for request in serve.incoming_requests() {
            assert_eq!(request.method(), &tiny_http::Method::Get);
            assert_eq!(request.url(), "/health");
            assert!(request.headers().iter().all(|header| {
                !header.field.equiv("Authorization")
                    && !header.field.equiv("X-TokenFold-Proxy-Token")
            }));
            if advertised.load(Ordering::SeqCst) {
                health["dashboard"] = serde_json::json!(true);
            }
            request
                .respond(tiny_http::Response::from_string(health.to_string()))
                .unwrap();
            probes += 1;
        }
        probes
    });

    let registry = data.join("run");
    std::fs::create_dir_all(&registry).unwrap();
    let path = registry.join(format!("proxy-{}.json", addr.port()));
    let lock_path = path.with_extension("lock");
    let lock = std::fs::File::create_new(&lock_path).unwrap();
    record["bind"] = serde_json::json!(addr);
    std::fs::write(&path, record.to_string()).unwrap();
    let stale = doctor();
    assert_eq!(dashboard(), serde_json::json!([]));
    lock.try_lock().unwrap();
    assert_eq!(dashboard(), serde_json::json!([])); // A live older proxy need not serve a dashboard.
    enabled.store(true, Ordering::SeqCst);
    let live = doctor();
    let routed = Command::new(bin())
        .current_dir(&root)
        .env("TOKENFOLD_CONFIG_DIR", &root)
        .env_remove("TOKENFOLD_CONFIG")
        .env("TOKENFOLD_DATA_DIR", &data)
        .env("CODEX_HOME", root.join("empty-codex"))
        .env("OPENAI_BASE_URL", format!("http://{addr}/v1"))
        .args(["doctor", "--agent", "codex", "--json"])
        .output()
        .unwrap();
    assert!(routed.status.success());
    let route: serde_json::Value = serde_json::from_slice(&routed.stdout).unwrap();
    assert_eq!(route["agent"]["verified_proxy"], true);
    assert_eq!(route["agent"]["route_source"], "environment");
    assert!(!route.to_string().contains("private-doctor-"));
    let url = format!("http://{addr}/dashboard");
    assert_eq!(dashboard(), serde_json::json!([url]));
    assert_eq!(run(&["dashboard"]), format!("{url}\n").as_bytes());
    record["instance_id"] = serde_json::json!("different-incarnation");
    std::fs::write(&path, record.to_string()).unwrap();
    let mismatched = doctor();
    assert_eq!(dashboard(), serde_json::json!([]));

    server.unblock();
    let probes = responder.join().unwrap();
    drop(lock);
    std::fs::remove_file(path).unwrap();
    std::fs::remove_file(lock_path).unwrap();
    std::fs::remove_dir(registry).unwrap();
    std::fs::remove_dir(data).unwrap();
    std::fs::remove_dir(root).unwrap();

    assert_eq!(
        live["proxies"],
        serde_json::json!([{"bind": addr, "preset": "balanced", "version_matches": false}])
    );
    assert_eq!(live["sessions"]["verified"], 1);
    assert_eq!(stale["sessions"]["stale"], 1);
    assert_eq!(mismatched["sessions"]["unverified"], 1);
    for result in [empty, stale, mismatched] {
        assert_eq!(result["proxies"], serde_json::json!([]));
    }
    assert!(!live.to_string().contains("private-doctor-"));
    assert_eq!(probes, 7, "stale records should not be probed");
}

fn unique_temp_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "tokenfold_cli_test_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

#[test]
fn inspect_request_id_reads_only_a_matching_private_canonical_receipt() {
    use std::io::Write;
    use tokenfold_core::{Fidelity, private_file, proxy_receipt::Receipt};
    let root = unique_temp_dir("receipt-path-canary");
    std::fs::create_dir(&root).unwrap();
    let id = "abcd0123456789ef";
    let path = root.join(format!("{id}.receipt.json"));
    let receipt =
        Receipt::observation(id.into(), 12, 8, false, Fidelity::Lossless, "ab".repeat(32));
    let bytes = serde_json::to_vec(&receipt).unwrap();
    private_file::create_new(&path)
        .unwrap()
        .write_all(&bytes)
        .unwrap();
    let inspect = |key: &str, extra: &[&str]| {
        Command::new(bin())
            .env_remove("TOKENFOLD_CONFIG")
            .env("TOKENFOLD_PROXY_RECEIPTS_DIR", &root)
            .env("TOKENFOLD_DATA_DIR", root.join("offline"))
            .args(["inspect", "--request-id", key])
            .args(extra)
            .output()
            .unwrap()
    };
    for extra in [&[][..], &["--receipts-dir", root.to_str().unwrap()]] {
        let result = inspect(id, extra);
        assert!(result.status.success(), "{result:?}");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&result.stdout).unwrap(),
            serde_json::to_value(&receipt).unwrap()
        );
    }
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert!(!root.join("offline").exists());
    let refuse = |key: &str, extra: &[&str]| {
        let result = inspect(key, extra);
        assert!(
            !result.status.success() && result.stdout.is_empty(),
            "{result:?}"
        );
        assert!(!String::from_utf8_lossy(&result.stderr).contains("canary"));
    };
    refuse("../private-canary", &[]);
    refuse(id, &["--format", "json"]);
    refuse(
        id,
        &["--receipt-file", root.join("write").to_str().unwrap()],
    );
    assert!(!root.join("write").exists());
    let other = "0000000000000000";
    let alias = root.join(format!("{other}.receipt.json"));
    std::fs::hard_link(&path, &alias).unwrap();
    refuse(id, &[]);
    std::fs::remove_file(&path).unwrap();
    refuse(other, &[]);
    private_file::create_new(&path)
        .unwrap()
        .write_all(br#"{"secret":"canary"}"#)
        .unwrap();
    refuse(id, &[]);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn retrieve_missing_hash_is_a_clear_nonzero_exit() {
    let store_dir = unique_temp_dir("retrieve_missing_store");
    let config_path = unique_temp_dir("retrieve_missing_config").with_extension("toml");
    std::fs::write(
        &config_path,
        format!(
            "[retrieval]\nbackend = \"filesystem\"\nstore_path = {:?}\n",
            store_dir.to_string_lossy().replace('\\', "/")
        ),
    )
    .unwrap();

    let out = Command::new(bin())
        .args([
            "retrieve",
            "0000000000000000000000000000000000000000000000000000000000000000",
            "--config",
        ])
        .arg(&config_path)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("no stored original found"),
        "stderr was: {stderr}"
    );
    assert!(out.stdout.is_empty());

    std::fs::remove_file(&config_path).ok();
}

#[test]
fn retrieve_query_returns_the_exact_original_or_no_output() {
    use tokenfold_core::retrieval_store::RetrievalStore;

    let root = unique_temp_dir("retrieve_query");
    let original = b" parser stopped at EOF\r\n preserve the rest \r\n";
    let marker = RetrievalStore::filesystem(&root)
        .store(original, "default", None)
        .unwrap();
    let retrieve = |text| {
        Command::new(bin())
            .args([
                "retrieve",
                &marker.hash,
                "--retrieval-store",
                root.to_str().unwrap(),
                "--query",
                text,
            ])
            .env("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "default")
            .output()
            .unwrap()
    };
    let matched = retrieve("PARSER");
    let missing = retrieve("query-canary");
    std::fs::remove_dir_all(root).unwrap();
    assert!(matched.status.success());
    assert_eq!(matched.stdout, original);
    assert_eq!(missing.status.code(), Some(8));
    assert!(missing.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&missing.stderr).contains("query-canary"));
}

#[test]
fn retrieve_on_a_report_file_says_no_storable_hash_rather_than_guessing() {
    let report_path = unique_temp_dir("retrieve_report").with_extension("json");
    let out = Command::new(bin())
        .args(["compress", &payload_path(), "--format", "openai", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    std::fs::write(&report_path, &out.stderr).unwrap();

    let out = Command::new(bin())
        .args(["retrieve", report_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("no storable hash in the current schema"),
        "stderr was: {stderr}"
    );

    std::fs::remove_file(&report_path).ok();
}

#[test]
fn diff_renders_a_compression_aware_header_and_body() {
    let dir = std::env::temp_dir();
    let raw = dir.join("tokenfold_cli_test_diff_raw.txt");
    let compressed = dir.join("tokenfold_cli_test_diff_compressed.txt");
    std::fs::write(&raw, "line one\nline two\nline three\n").unwrap();
    std::fs::write(&compressed, "line one\nline three\n").unwrap();

    let out = Command::new(bin())
        .args(["diff", raw.to_str().unwrap(), compressed.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("reduction"));
    assert!(stdout.contains("- line two"));

    std::fs::remove_file(&raw).ok();
    std::fs::remove_file(&compressed).ok();
}

// --- savings ledger, stats, gain, session -------------------------------------------------

fn analytics_config(body: &str) -> std::path::PathBuf {
    let path = unique_temp_dir("analytics_config").with_extension("toml");
    std::fs::write(&path, body).unwrap();
    path
}

#[test]
fn wrap_records_a_ledger_entry_that_stats_can_aggregate() {
    let ledger_path = unique_temp_dir("ledger_wrap").with_extension("db");
    let config_path = analytics_config(&format!(
        "[analytics]\nledger_db = {:?}\n",
        ledger_path.to_string_lossy().replace('\\', "/")
    ));

    let out = Command::new(bin())
        .env("TOKENFOLD_POLICY_DEADLINE_MS", "5000")
        .args(["wrap", "--config"])
        .arg(&config_path)
        .args(["--", "git", "--version"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let out = Command::new(bin())
        .args(["stats", "--json", "--config"])
        .arg(&config_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["requests"], 1);
    assert_eq!(value["commands"], 1);
    assert_eq!(value["wrapped_commands"], 1);
    assert_eq!(value["recent_requests"][0]["surface"], "wrap");

    std::fs::remove_file(&config_path).ok();
    std::fs::remove_file(&ledger_path).ok();
}

#[test]
fn analytics_disabled_writes_no_ledger_file() {
    let ledger_path = unique_temp_dir("ledger_disabled").with_extension("db");
    let config_path = analytics_config(&format!(
        "[analytics]\nenabled = false\nledger_db = {:?}\n",
        ledger_path.to_string_lossy().replace('\\', "/")
    ));

    let out = Command::new(bin())
        .args([
            "compress",
            &payload_path(),
            "--format",
            "openai",
            "--config",
        ])
        .arg(&config_path)
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(
        !ledger_path.exists(),
        "no ledger file should be created when [analytics].enabled is false"
    );

    std::fs::remove_file(&config_path).ok();
}

#[test]
fn compress_records_a_hashed_project_path_by_default() {
    let ledger_path = unique_temp_dir("ledger_hash").with_extension("db");
    let config_path = analytics_config(&format!(
        "[analytics]\nledger_db = {:?}\n",
        ledger_path.to_string_lossy().replace('\\', "/")
    ));

    let out = Command::new(bin())
        .args([
            "compress",
            &payload_path(),
            "--format",
            "openai",
            "--config",
        ])
        .arg(&config_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let ledger_text = std::fs::read_to_string(&ledger_path).unwrap();
    let record: serde_json::Value =
        serde_json::from_str(ledger_text.lines().next().unwrap()).unwrap();
    let expected_hash = format!(
        "sha256:{}",
        tokenfold_core::retrieval_store::hex_sha256(payload_path().as_bytes())
    );
    assert_eq!(record["project_hash"], expected_hash);

    std::fs::remove_file(&config_path).ok();
    std::fs::remove_file(&ledger_path).ok();
}

#[test]
fn compress_records_the_raw_project_path_when_hashing_is_disabled() {
    let ledger_path = unique_temp_dir("ledger_nohash").with_extension("db");
    let config_path = analytics_config(&format!(
        "[analytics]\nhash_project_paths = false\nledger_db = {:?}\n",
        ledger_path.to_string_lossy().replace('\\', "/")
    ));

    let out = Command::new(bin())
        .args([
            "compress",
            &payload_path(),
            "--format",
            "openai",
            "--config",
        ])
        .arg(&config_path)
        .output()
        .unwrap();
    assert!(out.status.success());

    let ledger_text = std::fs::read_to_string(&ledger_path).unwrap();
    let record: serde_json::Value =
        serde_json::from_str(ledger_text.lines().next().unwrap()).unwrap();
    assert_eq!(record["project_hash"], payload_path());

    std::fs::remove_file(&config_path).ok();
    std::fs::remove_file(&ledger_path).ok();
}

#[test]
fn stats_statusline_only_counts_retained_proxy_savings() {
    let path = unique_temp_dir("statusline").with_extension("db");
    let config = analytics_config("[analytics]\nenabled = true\n");
    let run = |extra: &[&str]| {
        Command::new(bin())
            .args(["stats", "--statusline", "--config"])
            .arg(&config)
            .arg("--ledger")
            .arg(&path)
            .args(extra)
            .output()
            .unwrap()
    };
    let check = |expected: &str| {
        let out = run(&[]);
        assert!(out.status.success(), "{out:?}");
        assert_eq!(out.stdout, expected.as_bytes());
        assert!(out.stderr.is_empty());
    };
    let json_first = Command::new(bin())
        .args(["--json", "stats", "--statusline", "--config"])
        .arg(&config)
        .output()
        .unwrap();
    assert!(!json_first.status.success());
    check("Tokenfold: no proxy data\n");
    assert!(!path.exists());
    let mut row = serde_json::json!({
        "request_id":"private", "timestamp":"0", "surface":"wrap", "format":"json",
        "preset":"default", "status":"compressed", "original_tokens":100,
        "compressed_tokens":60, "saved_tokens":40, "savings_pct":40.0,
        "estimator_is_exact":true
    });
    let wrap = row.to_string();
    row["surface"] = "proxy".into();
    let rows = format!("{wrap}\n{row}\n");
    std::fs::write(&path, &rows).unwrap();
    check("Tokenfold proxy: 40 tokens saved\n");
    row["compressed_tokens"] = 100.into();
    row["saved_tokens"] = 0.into();
    row["projected_saved_tokens"] = 90.into();
    row["estimator_is_exact"] = serde_json::Value::Null;
    let rows = format!("{rows}{row}\n");
    std::fs::write(&path, &rows).unwrap();
    check("Tokenfold proxy: ~40 tokens saved\n");
    for args in [
        &["--json"][..],
        &["--csv"],
        &["--window", "1d"],
        &["report"],
    ] {
        assert!(!run(args).status.success());
    }
    std::fs::write(&config, "[analytics]\nenabled = false\n").unwrap();
    check("Tokenfold: analytics off\n");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), rows);
    std::fs::remove_file(path).unwrap();
    std::fs::remove_file(config).unwrap();
}

#[test]
fn stats_aggregates_ad_hoc_report_glob_files() {
    let dir = unique_temp_dir("stats_glob");
    std::fs::create_dir_all(&dir).unwrap();

    for i in 0..2 {
        let out = Command::new(bin())
            .args(["compress", &payload_path(), "--format", "openai", "--json"])
            .output()
            .unwrap();
        assert!(out.status.success());
        std::fs::write(dir.join(format!("report_{i}.json")), &out.stderr).unwrap();
    }

    let pattern = dir.join("*.json").to_string_lossy().replace('\\', "/");
    // Disable ledger merging so this only counts the two glob-matched report files.
    let config_path = analytics_config("[analytics]\nenabled = false\n");

    let out = Command::new(bin())
        .args(["stats", &pattern, "--json", "--config"])
        .arg(&config_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["requests"], 2);

    std::fs::remove_dir_all(&dir).ok();
    std::fs::remove_file(&config_path).ok();
}

#[test]
fn stats_csv_output_has_a_summary_section_and_a_recent_requests_section() {
    let config_path = analytics_config("[analytics]\nenabled = false\n");

    let out = Command::new(bin())
        .args(["stats", "--csv", "--config"])
        .arg(&config_path)
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("schema_version,scope,window"));
    assert!(stdout.contains("request_id,timestamp,surface"));

    std::fs::remove_file(&config_path).ok();
}

#[test]
fn gain_reports_realized_savings_from_the_ledger_within_the_since_window() {
    let ledger_path = unique_temp_dir("gain_ledger").with_extension("db");
    let config_path = analytics_config(&format!(
        "[analytics]\nledger_db = {:?}\n",
        ledger_path.to_string_lossy().replace('\\', "/")
    ));

    // Provider savings are realized in eligible tool text, not envelope whitespace.
    let fixtures: serde_json::Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/sdk-prepare/requests.json"
    ))
    .unwrap();
    let fixture = &fixtures[0];
    let mut child = Command::new(bin())
        .args(["compress", "--format", "openai", "--config"])
        .arg(&config_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(fixture["call"]["request"].as_str().unwrap().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        out.stdout,
        fixture["expected"]["output"].as_str().unwrap().as_bytes()
    );
    let receipt: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();

    let out = Command::new(bin())
        .args(["gain", "--json", "--since", "30d", "--config"])
        .arg(&config_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["requests"], 1);
    assert!(value["saved_tokens"].as_u64().unwrap() > 0);
    assert_eq!(value["saved_tokens"], receipt["saved_tokens"]);

    std::fs::remove_file(&config_path).ok();
    std::fs::remove_file(&ledger_path).ok();
}

#[test]
fn session_reports_wrap_coverage_and_respects_recent_limit() {
    let ledger_path = unique_temp_dir("session_ledger").with_extension("db");
    let config_path = analytics_config(&format!(
        "[analytics]\nledger_db = {:?}\n",
        ledger_path.to_string_lossy().replace('\\', "/")
    ));

    for _ in 0..2 {
        let out = Command::new(bin())
            .env("TOKENFOLD_POLICY_DEADLINE_MS", "5000")
            .args(["wrap", "--config"])
            .arg(&config_path)
            .args(["--", "git", "--version"])
            .output()
            .unwrap();
        assert!(out.status.success());
    }

    let out = Command::new(bin())
        .args(["session", "--json", "--recent", "1", "--config"])
        .arg(&config_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["commands"], 2);
    assert_eq!(value["wrapped_commands"], 2);
    assert_eq!(value["recent_requests"].as_array().unwrap().len(), 1);

    std::fs::remove_file(&config_path).ok();
    std::fs::remove_file(&ledger_path).ok();
}

// --- declarative command filter registry --------------------------------------------------

fn filters_config(body: &str) -> std::path::PathBuf {
    let path = unique_temp_dir("filters_config").with_extension("toml");
    std::fs::write(&path, body).unwrap();
    path
}

fn write_test_filter_pack(path: &std::path::Path, pack_id: &str, pattern: &str, replacement: &str) {
    let toml_str = format!(
        r#"
schema_version = "1.0"

[pack]
id = "{pack_id}"
version = "1.0.0"

[[filters]]
id = "git-version-marker"
version = "1.0.0"
match_command = ["git", "--version"]

[[filters.stages]]
type = "replace"
pattern = "{pattern}"
replacement = "{replacement}"
"#
    );
    std::fs::write(path, toml_str).unwrap();
}

#[test]
fn shared_roots_keep_cli_config_precedence_and_place_ledger_and_filter_trust() {
    let root = unique_temp_dir("shared_roots_cli");
    let config = root.join("config");
    let data = root.join("data");
    let xdg = root.join("xdg");
    let home = root.join("home");
    let project = root.join("project");
    for dir in [&config, &project, &home, &xdg.join("tokenfold")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let preset_config = |preset| format!("[compression]\npreset = \"{preset}\"\n");
    std::fs::write(config.join("config.toml"), preset_config("aggressive")).unwrap();
    std::fs::write(
        xdg.join("tokenfold/config.toml"),
        preset_config("conservative"),
    )
    .unwrap();
    std::fs::write(home.join(".tokenfoldrc"), preset_config("conservative")).unwrap();
    let explicitly_selected = root.join("explicit.toml");
    std::fs::write(&explicitly_selected, preset_config("balanced")).unwrap();
    let command = || {
        let mut cmd = Command::new(bin());
        cmd.current_dir(&project)
            .env_remove("TOKENFOLD_CONFIG")
            .env_remove("TOKENFOLD_COMPRESSION_PRESET")
            .env_remove("TOKENFOLD_ANALYTICS_LEDGER_DB")
            .env_remove("TOKENFOLD_FILTERS_USER_FILTERS")
            .env_remove("TOKENFOLD_FILTERS_TRUST_STORE")
            .env("TOKENFOLD_ANALYTICS_ENABLED", "true")
            .env("TOKENFOLD_CONFIG_DIR", &config)
            .env("TOKENFOLD_DATA_DIR", &data)
            .env("XDG_CONFIG_HOME", &xdg)
            .env("XDG_DATA_HOME", &xdg)
            .env("HOME", &home);
        cmd
    };
    let read_json = |cmd: &mut Command| {
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    let preset =
        |cmd: &mut Command| read_json(cmd.args(["features", "status", "--json"]))["preset"].clone();
    assert_eq!(preset(&mut command()), "aggressive");
    assert_eq!(
        preset(command().env("TOKENFOLD_CONFIG_DIR", "../config")),
        "conservative"
    );
    assert_eq!(
        preset(
            command()
                .env_remove("TOKENFOLD_CONFIG_DIR")
                .env("XDG_CONFIG_HOME", root.join("missing-xdg"))
        ),
        "conservative"
    );
    assert_eq!(
        preset(command().env("TOKENFOLD_CONFIG_DIR", root.join("unused"))),
        "balanced"
    );
    std::fs::write(
        project.join("tokenfold.toml"),
        preset_config("conservative"),
    )
    .unwrap();
    assert_eq!(preset(&mut command()), "conservative");
    assert_eq!(
        preset(command().env("TOKENFOLD_CONFIG", &explicitly_selected)),
        "balanced"
    );
    assert_eq!(
        preset(
            command()
                .env("TOKENFOLD_CONFIG", project.join("tokenfold.toml"))
                .arg("--config")
                .arg(&explicitly_selected)
        ),
        "balanced"
    );

    let pack = config.join("filters.toml");
    write_test_filter_pack(&pack, "shared-root-user-pack", "git version", "GITVER");
    assert_eq!(
        read_json(command().args(["--json", "filters", "trust"]).arg(&pack))["trusted"],
        true
    );
    let packs = read_json(command().args(["--json", "filters", "list"]));
    assert!(
        packs
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["pack_id"] == "shared-root-user-pack" && row["trusted"] == true)
    );
    assert!(data.join("trusted_filters.json").is_file());

    let source = project.join("payload.txt");
    std::fs::write(&source, "local ledger check").unwrap();
    let compress = |cmd: &mut Command| {
        let output = cmd
            .args(["--quiet", "compress"])
            .arg(&source)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    compress(&mut command());
    assert!(data.join("ledger.db").is_file());
    let explicit_ledger = root.join("explicit.db");
    compress(command().env("TOKENFOLD_ANALYTICS_LEDGER_DB", &explicit_ledger));
    assert!(explicit_ledger.is_file());
    compress(
        command()
            .env("TOKENFOLD_DATA_DIR", "../data")
            .env("XDG_DATA_HOME", "."),
    );
    assert!(home.join(".local/share/tokenfold/ledger.db").is_file());
    assert!(!project.join("tokenfold/ledger.db").exists());
    assert!(!xdg.join("tokenfold/ledger.db").exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn filters_list_json_includes_all_three_built_ins() {
    let out = Command::new(bin())
        .args(["--json", "filters", "list"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout).unwrap();
    let built_in_pack_ids: Vec<&str> = rows
        .iter()
        .filter(|r| r["tier"] == "built_in")
        .map(|r| r["pack_id"].as_str().unwrap())
        .collect();
    assert!(built_in_pack_ids.contains(&"git-diff"));
    assert!(built_in_pack_ids.contains(&"git-status"));
    assert!(built_in_pack_ids.contains(&"build-test-log"));
    assert!(
        rows.iter()
            .all(|r| r["tier"] != "built_in" || r["trusted"] == true)
    );
}

#[test]
fn filters_verify_passes_for_built_ins() {
    let out = Command::new(bin())
        .args(["filters", "verify", "--require-all"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn filters_verify_require_all_fails_closed_on_a_bad_project_filter() {
    let project_path = unique_temp_dir("verify_bad_project").with_extension("toml");
    std::fs::write(
        &project_path,
        "schema_version = \"9.9\"\n\n[pack]\nid = \"bad\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    let config_path = filters_config(&format!(
        "[filters]\nproject_filters = {:?}\n",
        project_path.to_string_lossy().replace('\\', "/")
    ));

    let out = Command::new(bin())
        .args(["filters", "verify", "--require-all", "--config"])
        .arg(&config_path)
        .output()
        .unwrap();
    assert!(!out.status.success());

    // Without --require-all, the same failure is reported but the exit code stays 0.
    let out = Command::new(bin())
        .args(["filters", "verify", "--config"])
        .arg(&config_path)
        .output()
        .unwrap();
    assert!(out.status.success());

    std::fs::remove_file(&project_path).ok();
    std::fs::remove_file(&config_path).ok();
}

#[test]
fn filters_trust_then_wrap_applies_a_trusted_project_filter() {
    let project_path = unique_temp_dir("trust_wrap_project").with_extension("toml");
    let trust_path = unique_temp_dir("trust_wrap_trust").with_extension("json");
    write_test_filter_pack(&project_path, "test-project-pack", "git version", "GITVER");
    let config_path = filters_config(&format!(
        "[filters]\nproject_filters = {:?}\ntrust_store = {:?}\n",
        project_path.to_string_lossy().replace('\\', "/"),
        trust_path.to_string_lossy().replace('\\', "/"),
    ));

    let out = Command::new(bin())
        .args(["filters", "trust", "--config"])
        .arg(&config_path)
        .arg(&project_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let out = Command::new(bin())
        .args(["--json", "wrap", "--config"])
        .arg(&config_path)
        .args(["--", "git", "--version"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(report["command"]["filter_pack_id"], "test-project-pack");

    std::fs::remove_file(&project_path).ok();
    std::fs::remove_file(&trust_path).ok();
    std::fs::remove_file(&config_path).ok();
}

#[test]
fn wrap_no_growth_rejects_a_shorter_filter_with_higher_bpe_cost() {
    let raw = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let filtered = "a1b2c3d4e5f6g7h8i9j0";
    let estimator = tokenfold_core::pipeline::configured_estimator();
    assert!(filtered.len() < raw.len());
    assert!(estimator.count_bytes(filtered.as_bytes()) > estimator.count_bytes(raw.as_bytes()));
    let project = unique_temp_dir("filter_token_growth").with_extension("toml");
    let trust = unique_temp_dir("filter_token_growth_trust").with_extension("json");
    let capture = unique_temp_dir("filter_token_growth_capture").with_extension("gitconfig");
    write_test_filter_pack(&project, "costlier-shorter", raw, filtered);
    let pack = std::fs::read_to_string(&project)
        .unwrap()
        .replace("\"--version\"", "\"config\"");
    std::fs::write(&project, pack).unwrap();
    let config = filters_config(&format!(
        "[analytics]\nenabled = false\n[filters]\nproject_filters = {:?}\ntrust_store = {:?}\n",
        project.to_string_lossy().replace('\\', "/"),
        trust.to_string_lossy().replace('\\', "/"),
    ));
    std::fs::write(&capture, format!("[test]\n\tcapture = {raw}\n")).unwrap();
    assert!(
        Command::new(bin())
            .args(["filters", "trust", "--config"])
            .arg(&config)
            .arg(&project)
            .output()
            .unwrap()
            .status
            .success()
    );
    let child_output = Command::new("git")
        .args(["config", "--file"])
        .arg(&capture)
        .args(["--get", "test.capture"])
        .output()
        .unwrap();
    assert!(child_output.status.success());
    let out = Command::new(bin())
        .env("TOKENFOLD_POLICY_DEADLINE_MS", "5000")
        .args(["--json", "wrap", "--config"])
        .arg(&config)
        .args(["--", "git", "config", "--file"])
        .arg(&capture)
        .args(["--get", "test.capture"])
        .output()
        .unwrap();
    for path in [project, trust, capture, config] {
        std::fs::remove_file(path).unwrap();
    }
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, child_output.stdout);
    let report: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(report["command"]["never_worse_applied"], true);
    assert_eq!(report["command"]["filter_pack_id"], "costlier-shorter");
    assert_eq!(
        report["original_tokens"],
        estimator.count_bytes(&child_output.stdout)
    );
}

#[test]
fn wrap_workflow_tags_bypass_trusted_filters_before_rewriting() {
    let project = unique_temp_dir("workflow_filter").with_extension("toml");
    let trust = unique_temp_dir("workflow_trust").with_extension("json");
    let capture = unique_temp_dir("workflow_capture").with_extension("gitconfig");
    let original = "PROTECTED-WORKFLOW-CONTENT";
    write_test_filter_pack(&project, "workflow-filter", original, "x");
    let text = std::fs::read_to_string(&project)
        .unwrap()
        .replace("\"--version\"", "\"config\"");
    std::fs::write(&project, text).unwrap();
    let config = filters_config(&format!(
        "[filters]\nproject_filters = {:?}\ntrust_store = {:?}\n",
        project.to_string_lossy().replace('\\', "/"),
        trust.to_string_lossy().replace('\\', "/"),
    ));
    assert!(
        Command::new(bin())
            .args(["filters", "trust", "--config"])
            .arg(&config)
            .arg(&project)
            .output()
            .unwrap()
            .status
            .success()
    );
    for (payload, protected) in [
        (original.to_owned(), false),
        (format!("<workflow>{original}</workflow>"), true),
    ] {
        assert!(
            Command::new("git")
                .args(["config", "--file"])
                .arg(&capture)
                .args(["test.capture", &payload])
                .output()
                .unwrap()
                .status
                .success()
        );
        let raw = Command::new("git")
            .args(["config", "--file"])
            .arg(&capture)
            .args(["--get", "test.capture"])
            .output()
            .unwrap()
            .stdout;
        let output = Command::new(bin())
            .env("TOKENFOLD_POLICY_DEADLINE_MS", "5000")
            .args(["--json", "wrap", "--config"])
            .arg(&config)
            .args(["--", "git", "config", "--file"])
            .arg(&capture)
            .args(["--get", "test.capture"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        if protected {
            assert_eq!(output.stdout, raw);
            assert_eq!(report["bypass"]["reason"], "workflow_tag");
            assert!(report["command"]["filter_pack_id"].is_null());
        } else {
            assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "x");
            assert_eq!(report["command"]["filter_pack_id"], "workflow-filter");
        }
    }
    for path in [project, trust, capture, config] {
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn wrap_leaves_filter_pack_id_null_when_no_filter_matches() {
    // `git --version` doesn't match any built-in filter's `match_command`.
    let out = Command::new(bin())
        .args(["--json", "wrap", "--", "git", "--version"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let report: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    assert!(report["command"]["filter_pack_id"].is_null());
}

#[test]
fn wrap_git_status_stays_byte_identical_for_300_entries() {
    let root = unique_temp_dir("wrap_git_status_300");
    std::fs::create_dir(&root).unwrap();
    assert!(
        Command::new("git")
            .current_dir(&root)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
    );
    for n in 0..300 {
        std::fs::write(root.join(format!("entry-{n:03}.txt")), b"").unwrap();
    }
    let args = [
        "-c",
        "color.status=false",
        "status",
        "--untracked-files=all",
    ];
    let raw = Command::new("git")
        .current_dir(&root)
        .args(args)
        .output()
        .unwrap();
    assert!(raw.status.success());
    assert!(raw.stderr.is_empty());
    assert!(raw.stdout.split(|byte| *byte == b'\n').count() > 300);
    for args in [args.as_slice(), &args[2..]] {
        let out = Command::new(bin())
            .current_dir(&root)
            .env("TOKENFOLD_ANALYTICS_ENABLED", "false")
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "color.status")
            .env("GIT_CONFIG_VALUE_0", "false")
            .args(["--quiet", "wrap", "--", "git"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
        assert!(
            out.stdout == raw.stdout,
            "wrapped git status changed or lost entries"
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn wrap_truncates_only_after_persisting_the_exact_screened_original() {
    let root = unique_temp_dir("wrap_screened_truncation");
    std::fs::create_dir(&root).unwrap();
    assert!(
        Command::new("git")
            .current_dir(&root)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
    );
    let pack = root.join("filters.toml");
    std::fs::write(
        &pack,
        r#"
schema_version = "1.0"
[pack]
id = "wrap-truncation-test"
version = "1.0.0"
[[filters]]
id = "test-logs"
version = "1.0.0"
match_command = ["git", "cat-file", "blob"]
[[filters.stages]]
type = "max_lines"
limit = 12
"#,
    )
    .unwrap();
    let store = root.join("store");
    let config = root.join("tokenfold.toml");
    let config_text = |path: &std::path::Path| {
        format!(
            "[filters]\nproject_filters = {:?}\ntrust_project_filters = true\n[retrieval]\nstore_path = {:?}\nnamespace = \"wrap-test\"\n",
            pack.to_string_lossy().replace('\\', "/"),
            path.to_string_lossy().replace('\\', "/"),
        )
    };
    std::fs::write(&config, config_text(&store)).unwrap();
    let blob = |contents: &[u8]| {
        std::fs::write(root.join("child-output"), contents).unwrap();
        let output = Command::new("git")
            .current_dir(&root)
            .args(["hash-object", "-w", "--", "child-output"])
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let wrapped_with_config = |hash: &str, store_originals: bool, explicit: bool| {
        let mut cmd = Command::new(bin());
        cmd.current_dir(&root)
            .env("TOKENFOLD_ANALYTICS_ENABLED", "false")
            .env_remove("TOKENFOLD_CONFIG")
            .env_remove("TOKENFOLD_RETRIEVAL_STORE_ORIGINALS")
            .args(["--quiet", "wrap"]);
        if explicit {
            cmd.arg("--config").arg(&config);
        }
        if store_originals {
            cmd.arg("--store-originals");
        }
        let out = cmd
            .args(["--", "git", "cat-file", "blob", hash])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let wrapped = |hash: &str, store_originals| wrapped_with_config(hash, store_originals, true);
    let head = (0..200)
        .map(|n| format!("test case_{n:03} ... ok\n"))
        .collect::<String>();
    let tail = "test final_case ... FAILED\ntest result: FAILED\n";
    let clean = format!("{head}{tail}");
    let clean_hash = blob(clean.as_bytes());
    assert!(
        wrapped(&clean_hash, false) == clean,
        "truncated without opting into storage"
    );
    assert!(!store.exists());

    let malformed = format!("{{ \"items\": [\n{}", "  {\"id\": 42},\n".repeat(32));
    let malformed_hash = blob(malformed.as_bytes());
    let out = Command::new(bin())
        .current_dir(&root)
        .env("TOKENFOLD_ANALYTICS_ENABLED", "false")
        .args(["--json", "wrap", "--store-originals", "--config"])
        .arg(&config)
        .args(["--", "git", "cat-file", "blob", &malformed_hash])
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", out.stderr);
    let receipt: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    assert!(
        out.stdout == malformed.as_bytes(),
        "malformed JSON must bypass the command filter"
    );
    assert_eq!(receipt["bypass"]["reason"], "invalid_json");
    assert_eq!(receipt["command"]["bypass_reason"], "invalid_json");
    assert!(!store.exists(), "malformed JSON must not enter retrieval");

    let explicit_json = run_stdin(&["compress", "--format", "json"], malformed.as_bytes());
    assert_eq!(explicit_json.status.code(), Some(2));
    assert!(explicit_json.stdout.is_empty());

    let no_time = Command::new(bin())
        .current_dir(&root)
        .env("TOKENFOLD_POLICY_DEADLINE_MS", "0")
        .env("TOKENFOLD_ANALYTICS_ENABLED", "false")
        .args(["--json", "wrap", "--store-originals", "--config"])
        .arg(&config)
        .args(["--", "git", "cat-file", "blob", &clean_hash])
        .output()
        .unwrap();
    assert!(no_time.status.success(), "{:?}", no_time.stderr);
    assert_eq!(no_time.stdout, clean.as_bytes());
    let report: serde_json::Value = serde_json::from_slice(&no_time.stderr).unwrap();
    assert_eq!(report["bypass"]["reason"], "deadline");
    assert!(report["command"]["filter_pack_id"].is_null());
    assert!(
        !store.exists(),
        "zero deadline must not publish truncation evidence"
    );

    std::fs::write(
        &config,
        format!(
            "{}\n[policy]\ndeadline_ms = 5000\nshell_lossy_min_chars = 10000\n",
            config_text(&root.join("threshold-store"))
        ),
    )
    .unwrap();
    let below_size = wrapped(&clean_hash, true);
    assert!(
        !below_size.contains("[tokenfold:retrieve hash=") && below_size.contains("test final_case"),
        "bounded wrap filter ran below the configured shell size",
    );
    std::fs::write(&config, config_text(&store)).unwrap();

    // A combined blob alone lets one detected credential hide another missed store veto.
    let (before, after) = head.split_at(head.len() / 2);
    let check_omitted = |raw: &str, masked: &str| {
        let input = format!("{before}{raw}\n{after}{tail}");
        let output = wrapped(&blob(input.as_bytes()), true);
        assert_eq!(output, format!("{before}{masked}\n{after}{tail}"));
        assert!(!store.exists(), "screening must precede store creation");
    };
    let api_key = "[REDACTED:api_key]";
    let vectors = [
        ("sk-TESTONLY0123456789abcdefghijkl", api_key),
        ("sk-ant-api03-synthetic_wrap_never_a_key", api_key),
        ("sk-proj-synthetic_wrap_never_a_key", api_key),
        ("sk-test-only-hyphenated-wrap-key", api_key),
        ("ghp_synthetic_wrap_never_a_key", api_key),
        ("github_pat_synthetic_wrap_never_a_key", api_key),
        (
            "eyJsynthetic123456789.fixture_PAYLOAD-987654321.TESTONLY-signature",
            "[REDACTED:jwt]",
        ),
        ("AKIAIOSFODNN7EXAMPLE", "[REDACTED:aws_key]"),
        (
            "Bearer synthetic-wrap-only.12345.example-test-0123456789",
            "Bearer [REDACTED:bearer_token]",
        ),
        (
            "https://user:synthetic-123456789-TEST-only@example.invalid/",
            "https://[REDACTED-BASIC-AUTH]@example.invalid/",
        ),
        (
            "-----BEGIN PRIVATE KEY-----\nVEVTVC1PTkxZ\n-----END PRIVATE KEY-----",
            "[REDACTED:private_key]",
        ),
        (
            "-----BEGIN RSA PRIVATE KEY-----\nVEVTVC1PTkxZ\n-----END RSA PRIVATE KEY-----",
            "[REDACTED:private_key]",
        ),
    ];
    for (raw, masked) in vectors {
        check_omitted(raw, masked);
    }
    // The no-growth fallback uses a compact mask for short tokens.
    check_omitted("eyJx.y.z", "*");
    check_omitted(
        &vectors.map(|(raw, _)| raw).join("\n"),
        &vectors.map(|(_, masked)| masked).join("\n"),
    );

    std::fs::write(
        &config,
        format!("{}store_originals = true\n", config_text(&store)),
    )
    .unwrap();
    for flag in [false, true] {
        assert!(
            wrapped_with_config(&clean_hash, flag, false) == clean,
            "auto-discovered config directed a persistence write"
        );
        assert!(!store.exists());
    }

    for restriction in [
        "backend = \"memory\"",
        "max_store_bytes = 1",
        "max_restore_bytes = 1",
        "authorized_namespaces = [\"different\"]",
        "ttl_seconds = 0",
        "ttl_seconds = 1",
    ] {
        std::fs::write(&config, format!("{}{restriction}\n", config_text(&store))).unwrap();
        assert!(
            wrapped(&clean_hash, true) == clean,
            "truncated under {restriction}"
        );
        assert!(!store.join("wrap-test").exists());
    }
    std::fs::write(&config, config_text(&store)).unwrap();
    let truncated = Command::new(bin())
        .current_dir(&root)
        .env("TOKENFOLD_ANALYTICS_ENABLED", "false")
        .args(["--json", "wrap", "--store-originals", "--config"])
        .arg(&config)
        .args(["--", "git", "cat-file", "blob", &clean_hash])
        .output()
        .unwrap();
    assert!(truncated.status.success(), "{:?}", truncated.stderr);
    let truncated_receipt: serde_json::Value = serde_json::from_slice(&truncated.stderr).unwrap();
    assert_eq!(truncated_receipt["retrieval"]["marker_count"], 1);
    assert_eq!(
        truncated_receipt["feature_digest"],
        receipt["feature_digest"]
    );
    let output = String::from_utf8(truncated.stdout).unwrap();
    assert!(output.starts_with("test case_000") && output.contains(tail));
    assert!(!output.contains("test case_100"));
    let marker = output
        .lines()
        .find(|line| line.starts_with("[tokenfold:retrieve "))
        .unwrap();
    let reference = tokenfold_core::retrieval_store::parse_retrieval_reference(marker).unwrap();
    assert_eq!(reference.namespace.as_deref(), Some("wrap-test"));
    let raw_store = tokenfold_core::retrieval_store::RetrievalStore::filesystem(&store);
    let resolved = tokenfold_core::retrieval_store::resolve_markers(
        output.as_bytes(),
        Some(&raw_store),
        "wrap-test",
        &["wrap-test".into()],
        None,
    )
    .unwrap();
    let tokenfold_core::retrieval_store::RetrievalOutcome::Found(resolved) = resolved else {
        panic!("the actual wrap output must round-trip: {resolved:?}");
    };
    assert_eq!(resolved.bytes, clean.as_bytes());
    assert_eq!(resolved.marker_count, 1);
    let restored = Command::new(bin())
        .current_dir(&root)
        .args(["retrieve", "--config"])
        .arg(&config)
        .arg(&reference.hash)
        .output()
        .unwrap();
    assert!(restored.status.success());
    assert_eq!(restored.stdout, clean.as_bytes());
    let strategy = Command::new(bin())
        .current_dir(&root)
        .args(["--json", "retrieve", "--config"])
        .arg(&config)
        .arg(marker)
        .output()
        .unwrap();
    assert!(strategy.status.success());
    assert_eq!(strategy.stdout, clean.as_bytes());
    let receipt: serde_json::Value =
        serde_json::from_slice(&strategy.stderr).expect("wrap marker must report its producer");
    assert_eq!(
        receipt["strategies"],
        serde_json::json!([{"id":"wrap_truncation","version":"1.0.0"}])
    );
    assert_eq!(
        std::fs::read_dir(store.join("wrap-test")).unwrap().count(),
        2
    );

    // Styling changes without line truncation must also preserve the pre-filter bytes.
    let original_pack = std::fs::read_to_string(&pack).unwrap();
    std::fs::write(
        &pack,
        original_pack.replace("type = \"max_lines\"\nlimit = 12", "type = \"strip_ansi\""),
    )
    .unwrap();
    let styled: String = (0..80)
        .map(|i| format!("\x1b[1m\x1b[91merror\x1b[0m: broken build {i}\n"))
        .collect();
    let styled_hash = blob(styled.as_bytes());
    let preview = wrapped(&styled_hash, true);
    assert!(preview.starts_with("error: broken build 0\n"));
    assert!(preview.contains("[tokenfold:retrieve "));
    let restored = tokenfold_core::retrieval_store::resolve_markers(
        preview.as_bytes(),
        Some(&raw_store),
        "wrap-test",
        &["wrap-test".into()],
        None,
    )
    .unwrap();
    let tokenfold_core::retrieval_store::RetrievalOutcome::Found(restored) = restored else {
        panic!("filtered output must restore the original capture");
    };
    assert_eq!(restored.bytes, styled.as_bytes());
    assert!(!wrapped(&styled_hash, false).contains("[tokenfold:retrieve "));

    let blocked = root.join("not-a-directory");
    std::fs::write(&blocked, b"keep this file").unwrap();
    std::fs::write(&config, config_text(&blocked)).unwrap();
    assert_eq!(wrapped(&styled_hash, true), styled);
    std::fs::write(&pack, original_pack).unwrap();
    assert!(
        wrapped(&clean_hash, true) == clean,
        "truncated despite a failed filesystem store"
    );
    assert_eq!(std::fs::read(&blocked).unwrap(), b"keep this file");
    std::fs::remove_dir_all(root).unwrap();
}

fn run_stdin(args: &[&str], input: &[u8]) -> std::process::Output {
    let mut child = Command::new(bin())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Err(error) = child.stdin.take().unwrap().write_all(input) {
        assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
    }
    child.wait_with_output().unwrap()
}

#[test]
fn v2_default_compress_has_pure_payload_and_json_receipt() {
    let input = br#"{"items":[{"id":1},{"id":2}]}"#;
    let out = run_stdin(&["compress", "--format", "json"], input);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(serde_json::from_slice::<serde_json::Value>(&out.stdout).is_ok());
    let receipt: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(receipt["schema_version"], "2.2");
    assert_eq!(receipt["preset"], "balanced");
    assert_eq!(receipt["budget"]["status"], "not_requested");
}

#[test]
fn v2_inspect_writes_only_receipt_and_can_redirect_it() {
    let input = br#"{"a": 1}"#;
    let out = run_stdin(&["inspect", "--format", "json"], input);
    assert!(out.status.success());
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["schema_version"],
        "2.2"
    );

    let path = std::env::temp_dir().join(format!("tokenfold_receipt_{}.json", std::process::id()));
    let mut child = Command::new(bin())
        .args(["inspect", "--format", "json", "--receipt-file"])
        .arg(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert!(out.stdout.is_empty());
    assert!(serde_json::from_slice::<serde_json::Value>(&std::fs::read(&path).unwrap()).is_ok());
    std::fs::remove_file(path).ok();
}

#[test]
fn fenced_patch_keeps_git_diff_format_on_auto_compression() {
    let input = b"```diff\n--- a/file\n+++ b/file\n@@ -1 +1 @@\n-old\n+new\n```\n";
    let detected = run_stdin(&["detect"], input);
    assert!(detected.status.success());
    assert_eq!(String::from_utf8_lossy(&detected.stdout).trim(), "diff");
    let inspected = run_stdin(&["inspect", "--format", "auto"], input);
    assert!(inspected.status.success(), "{:?}", inspected.stderr);
    let receipt: serde_json::Value = serde_json::from_slice(&inspected.stdout).unwrap();
    assert_eq!(receipt["format"], "git_diff");
}

#[test]
fn benchmark_explicit_auto_matches_the_default_format() {
    let fixture = payload_path();
    let run = |format: &[&str]| {
        let output = Command::new(bin())
            .args(["--json", "benchmark", &fixture])
            .args(format)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        let rows: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        rows[0]["report"].clone()
    };
    let default = run(&[]);
    assert_eq!(default["format"], "openai_json");
    assert_eq!(run(&["--format", "auto"]), default);
}

#[test]
fn v2_hard_target_suppresses_payload_and_output_file() {
    let path = std::env::temp_dir().join(format!("tokenfold_hard_{}.json", std::process::id()));
    std::fs::remove_file(&path).ok();
    let mut child = Command::new(bin())
        .args([
            "compress",
            "--format",
            "json",
            "--target-tokens",
            "1",
            "--require-target",
            "--output",
        ])
        .arg(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"items":[1,2,3,4]}"#)
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(7));
    assert!(out.stdout.is_empty());
    assert!(!path.exists());
    assert!(String::from_utf8_lossy(&out.stderr).contains("budget unmet"));
}

#[test]
fn v2_toon_compress_decodes_to_original_json_value() {
    let input = br#"{"users":[{"id":1,"name":"Ada"},{"id":2,"name":"Lin"}]}"#;
    let compressed = run_stdin(
        &["compress", "--format", "json", "--encoding", "toon"],
        input,
    );
    assert!(
        compressed.status.success(),
        "{}",
        String::from_utf8_lossy(&compressed.stderr)
    );
    let decoded = run_stdin(&["decode", "--from", "toon"], &compressed.stdout);
    assert!(
        decoded.status.success(),
        "{}",
        String::from_utf8_lossy(&decoded.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&decoded.stdout).unwrap(),
        serde_json::from_slice::<serde_json::Value>(input).unwrap(),
    );
}

#[test]
fn toon_compression_refuses_independent_byte_and_token_growth_before_publication() {
    let estimator = tokenfold_core::pipeline::configured_estimator();
    let fixtures = [
        (br#"{"x":[1,2]}"#.as_slice(), false, true, "token count"),
        (
            br#"{"e":{"d":{"c":{"b":{"a":"hello"}}}}}"#.as_slice(),
            true,
            false,
            "byte size",
        ),
    ];
    let store = unique_temp_dir("toon_growth_store");
    let file = unique_temp_dir("toon_growth_output").with_extension("toon");
    let config = unique_temp_dir("toon_growth_config").with_extension("toml");
    std::fs::write(
        &config,
        "[analytics]\nenabled = false\n[retrieval]\nstore_originals = true\n",
    )
    .unwrap();
    for (raw, more_bytes, more_tokens, reason) in fixtures {
        let encoded = tokenfold_core::encode_toon(raw).unwrap();
        assert_eq!(encoded.len() > raw.len(), more_bytes);
        assert_eq!(
            estimator.count_bytes(&encoded) > estimator.count_bytes(raw),
            more_tokens
        );
        let out = run_stdin(
            &[
                "--config",
                config.to_str().unwrap(),
                "compress",
                "--format",
                "json",
                "--encoding",
                "toon",
                "--retrieval-store",
                store.to_str().unwrap(),
                "--output",
                file.to_str().unwrap(),
            ],
            raw,
        );
        assert_eq!(
            out.status.code(),
            Some(2),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(String::from_utf8_lossy(&out.stderr).contains(reason));
        assert!(out.stdout.is_empty());
        assert!(!store.exists() && !file.exists());
    }
    std::fs::remove_file(config).unwrap();
}

#[test]
fn toon_compression_may_trade_intermediate_savings_without_growing_the_input() {
    let raw = br#"{
        "x": [
            1,
            2
        ]
    }"#;
    let out = run_stdin(&["compress", "--format", "json", "--encoding", "toon"], raw);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(report["output_encoding"], "toon");
    assert!(report["encoding"]["token_delta"].as_i64().unwrap() > 0);
    assert!(
        report["compressed_tokens"].as_u64().unwrap()
            <= report["original_tokens"].as_u64().unwrap()
    );
    assert!(out.stdout.len() < raw.len());
    assert_eq!(
        tokenfold_core::decode(&out.stdout, tokenfold_core::DecodeFormat::Toon).unwrap(),
        br#"{"x":[1,2]}"#
    );
}

#[test]
fn toon_metrics_example_round_trips() {
    let input = include_bytes!("../../../examples/toon_metrics.json");
    let compressed = run_stdin(
        &[
            "compress",
            "--format",
            "json",
            "--preset",
            "conservative",
            "--encoding",
            "toon",
        ],
        input,
    );
    assert!(
        compressed.status.success(),
        "{}",
        String::from_utf8_lossy(&compressed.stderr)
    );
    let decoded = run_stdin(&["decode", "--from", "toon"], &compressed.stdout);
    assert!(
        decoded.status.success(),
        "{}",
        String::from_utf8_lossy(&decoded.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&decoded.stdout).unwrap(),
        serde_json::from_slice::<serde_json::Value>(input).unwrap(),
    );
}

#[test]
fn v2_pruning_dependencies_and_removed_flags_fail_early() {
    let out = run_stdin(
        &["compress", "--format", "json", "--prune"],
        br#"{"a":[1,2]}"#,
    );
    assert_eq!(out.status.code(), Some(5));
    for removed in [
        "--mode",
        "--lossy",
        "--dry-run",
        "--unsafe-disable-redaction",
    ] {
        let out = run_stdin(&["compress", removed], b"x");
        assert_eq!(out.status.code(), Some(2), "{removed}");
    }
}

#[test]
fn fidelity_permissions_distinguish_inline_recoverable_and_unrecoverable_output() {
    use tokenfold_core::retrieval_store::{RetrievalOutcome, RetrievalStore};
    let raw = serde_json::json!({"keep":[8,9,10,11],"rows":(0..64).collect::<Vec<_>>()});
    let compact = raw.to_string();
    let forbidden = unique_temp_dir("unauthorized_fidelity");
    let path = forbidden.to_str().unwrap();
    let refused = run_stdin(
        &[
            "compress",
            "--fidelity",
            "lossy",
            "--keep-ratio",
            "0.4",
            "--retrieval-store",
            path,
        ],
        compact.as_bytes(),
    );
    assert_eq!(refused.status.code(), Some(5));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("--allow-unrecoverable"));
    assert!(refused.stdout.is_empty());
    assert!(!forbidden.exists());

    let lossless = run_stdin(&["compress", "--target-tokens", "1"], compact.as_bytes());
    assert!(lossless.status.success());
    assert_eq!(lossless.stdout, compact.as_bytes());
    let report: serde_json::Value = serde_json::from_slice(&lossless.stderr).unwrap();
    assert_eq!(report["fidelity"], "lossless");

    let lossy = run_stdin(
        &[
            "compress",
            "--fidelity",
            "lossy",
            "--allow-unrecoverable",
            "--keep-ratio",
            "0.4",
            "--preserve",
            "keep",
            "--retrieval-store",
            path,
        ],
        compact.as_bytes(),
    );
    assert!(
        lossy.status.success(),
        "{}",
        String::from_utf8_lossy(&lossy.stderr)
    );
    let reduced: serde_json::Value = serde_json::from_slice(&lossy.stdout).unwrap();
    let report: serde_json::Value = serde_json::from_slice(&lossy.stderr).unwrap();
    let rows = reduced["rows"].as_array().unwrap();
    assert!(!rows.is_empty() && rows.len() < 64);
    assert!(
        rows.windows(2)
            .all(|pair| pair[0].as_u64() < pair[1].as_u64())
    );
    assert!(rows.iter().all(serde_json::Value::is_u64));
    assert_eq!(reduced["keep"], raw["keep"]);
    assert_eq!(report["fidelity"], "lossy");
    assert_eq!(report["pruning"]["evidence_refs"], 0);
    assert_eq!(report["pruning"]["pruned_items"], 64 - rows.len());
    assert!(!forbidden.exists());

    let store = unique_temp_dir("reversible_fidelity");
    let original = serde_json::json!({"rows":(0..20).map(|id|
        serde_json::json!({"id":id,"detail":"reversible evidence is kept outside this payload ".repeat(12)})
    ).collect::<Vec<_>>()});
    let reversible = run_stdin(
        &[
            "compress",
            "--fidelity",
            "reversible",
            "--keep-ratio",
            "0.4",
            "--target-tokens",
            "1500",
            "--require-target",
            "--retrieval-store",
            store.to_str().unwrap(),
        ],
        original.to_string().as_bytes(),
    );
    assert!(
        reversible.status.success(),
        "{}",
        String::from_utf8_lossy(&reversible.stderr)
    );
    let output: serde_json::Value = serde_json::from_slice(&reversible.stdout).unwrap();
    let report: serde_json::Value = serde_json::from_slice(&reversible.stderr).unwrap();
    let lookup = RetrievalStore::filesystem(&store);
    let mut evidence = 0;
    for (actual, expected) in output["rows"]
        .as_array()
        .unwrap()
        .iter()
        .zip(original["rows"].as_array().unwrap())
    {
        if let Some(marker) = actual.get("$tf_ref") {
            let RetrievalOutcome::Found(bytes) = lookup.retrieve(
                marker["hash"].as_str().unwrap(),
                marker["namespace"].as_str().unwrap(),
            ) else {
                panic!("every emitted marker must resolve");
            };
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
                *expected
            );
            evidence += 1;
        } else {
            assert_eq!(actual, expected);
        }
    }
    assert!(evidence > 0);
    assert_eq!(output["rows"].as_array().unwrap().len(), 20);
    assert_eq!(report["fidelity"], "reversible");
    assert_eq!(report["budget"]["status"], "met");
    assert_eq!(report["pruning"]["evidence_refs"], evidence);
    let parsed =
        tokenfold_core::report::CompressionReport::parse_versioned(&reversible.stderr).unwrap();
    assert_eq!(parsed.fidelity, Some(tokenfold_core::Fidelity::Reversible));
}

#[test]
fn fidelity_hard_target_does_not_publish_evidence_for_suppressed_output() {
    let original = serde_json::json!({"rows":(0..20).map(|id|
        serde_json::json!({"id":id,"detail":"reversible evidence must not outlive a refused payload ".repeat(12)})
    ).collect::<Vec<_>>()});
    for (fidelity, backup) in [
        ("lossless", true),
        ("reversible", false),
        ("reversible", true),
    ] {
        let store = unique_temp_dir("hard_target_fidelity");
        let config = unique_temp_dir("hard_target_fidelity_config").with_extension("toml");
        std::fs::write(
            &config,
            format!("[retrieval]\nstore_originals = {backup}\n"),
        )
        .unwrap();
        let args = [
            "--config",
            config.to_str().unwrap(),
            "compress",
            "--fidelity",
            fidelity,
            "--target-tokens",
            "1",
            "--require-target",
            "--retrieval-store",
            store.to_str().unwrap(),
        ];
        let out = run_stdin(&args, original.to_string().as_bytes());
        std::fs::remove_file(config).unwrap();
        assert_eq!(out.status.code(), Some(7), "{:?}", out.stderr);
        assert!(out.stdout.is_empty());
        assert!(
            !store.exists(),
            "refused {fidelity} must not open its store"
        );
    }
}

#[test]
fn golden_reversible_provider_prose_cli_preserves_the_wire() {
    use serde_json::{Value, json};
    use tokenfold_core::retrieval_store::{RetrievalOutcome, RetrievalStore, resolve_markers};

    let root = unique_temp_dir("cli-provider-prose");
    let (mut request, source) = provider_prose::request();
    request["tools"] = json!([serde_json::from_str::<Value>(
        &tokenfold_adapters::sdk::retrieve_tool_json("openai_chat").unwrap()
    )
    .unwrap()]);
    let nested = json!({"record":{"memo":source,"keep":"metadata"}}).to_string();
    for (original, kind) in [(&source, "prose"), (&nested, "json_text")] {
        *request.pointer_mut(provider_prose::PATH).unwrap() = json!(original);
        let output = run_stdin(
            &[
                "compress",
                "--format",
                "openai_json",
                "--fidelity",
                "reversible",
                "--keep-ratio",
                "0.5",
                "--retrieval-store",
                root.to_str().unwrap(),
            ],
            request.to_string().as_bytes(),
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let frame = if kind == "prose" {
            provider_prose::assert_published(&output.stdout, &root, &source)
        } else {
            let body: Value = serde_json::from_slice(&output.stdout).unwrap();
            let marked = body
                .pointer(provider_prose::PATH)
                .unwrap()
                .as_str()
                .unwrap();
            assert!(marked.contains("$tf_text_v1"));
            let store = RetrievalStore::filesystem(&root);
            let RetrievalOutcome::Found(restored) =
                resolve_markers(marked.as_bytes(), Some(&store), "default", &[], None).unwrap()
            else {
                panic!("nested CLI result has no evidence");
            };
            assert_eq!(restored.bytes, original.as_bytes());
            marked.to_owned()
        };
        *request.pointer_mut(provider_prose::PATH).unwrap() = json!(frame);
        assert_eq!(output.stdout, request.to_string().as_bytes());
        let receipt: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(receipt["units"][0]["kind"], kind);
        assert_eq!(receipt["quality"]["gate_passed"], false);
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn golden_lossless_search_fold_cli_preserves_grep_hits() {
    let path = "src/warehouse/dispatch/known-failures/incident-response/reference/data.rs";
    let source = [
        "match one",
        "a different snippet",
        "leave trailing space ",
        "final hit",
    ]
    .into_iter()
    .enumerate()
    .map(|(index, snippet)| format!("{path}:{}:{snippet}", index + 1))
    .collect::<Vec<_>>()
    .join("\r\n");
    let output = run_stdin(
        &[
            "compress",
            "--enable",
            "search_fold",
            "--fidelity",
            "lossless",
        ],
        source.as_bytes(),
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.starts_with(b"__tf_searchfold1__\n"));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout)
            .matches(path)
            .count(),
        1
    );
    let restored = run_stdin(&["decode", "--from", "text"], &output.stdout);
    assert!(
        restored.status.success(),
        "{}",
        String::from_utf8_lossy(&restored.stderr)
    );
    assert_eq!(restored.stdout, source.as_bytes());
}

#[test]
fn golden_native_stanza_runs_decode_automatically_and_disable_as_a_group() {
    let stanza = "The dispatcher records the old path before cutting over.\r\nThe alternate queue remains ready for retry.\r\n\r\n";
    let source = format!("{}final line without newline", stanza.repeat(12));
    let opts = [
        "compress",
        "--enable",
        "stanza_runs",
        "--compressors",
        "stanza_runs",
        "--fidelity",
        "lossless",
    ];
    let folded = run_stdin(&opts, source.as_bytes());
    assert!(
        folded.status.success(),
        "{}",
        String::from_utf8_lossy(&folded.stderr)
    );
    assert!(folded.stdout.starts_with(b"__tf_nativefold1__\n"));
    assert_eq!(
        run_stdin(&["decode"], &folded.stdout).stdout,
        source.as_bytes()
    );
    let mut disabled = opts.to_vec();
    disabled.extend(["--disable", "native_folds"]);
    let passthrough = run_stdin(&disabled, source.as_bytes());
    assert!(passthrough.status.success());
    assert_eq!(passthrough.stdout, source.as_bytes());
}

#[test]
fn golden_cross_turn_line_dedup_cli_restores_the_provider_wire() {
    use serde_json::json;

    let repeated = (0..20)
        .map(|n| {
            format!("Inventory callback {n} reports dispatch reconciliation has completed.\r\n")
        })
        .collect::<String>();
    let body = json!({"model":"fixture","messages":[
        {"role":"user","content":"Keep the cache prefix byte-identical."},
        {"role":"assistant","tool_calls":[{"id":"a","type":"function","function":{"name":"queue","arguments":"{}"}}]},
        {"role":"tool","tool_call_id":"a","content":format!("first\r\n{repeated}")},
        {"role":"assistant","tool_calls":[{"id":"b","type":"function","function":{"name":"queue","arguments":"{}"}}]},
        {"role":"tool","tool_call_id":"b","content":format!("second\n{repeated}tail")}
    ]});
    let original = serde_json::to_vec_pretty(&body).unwrap();
    let folded = run_stdin(
        &[
            "compress",
            "--format",
            "openai_json",
            "--fidelity",
            "lossless",
            "--enable",
            "cross_turn_dedup",
            "--compressors",
            "cross_turn_dedup",
        ],
        &original,
    );
    assert!(
        folded.status.success(),
        "{}",
        String::from_utf8_lossy(&folded.stderr)
    );
    assert!(String::from_utf8_lossy(&folded.stdout).contains("[tf-dedup:v=2:ref="));
    let restored = run_stdin(&["decode", "--from", "openai_chat"], &folded.stdout);
    assert!(
        restored.status.success(),
        "{}",
        String::from_utf8_lossy(&restored.stderr)
    );
    assert_eq!(restored.stdout, original);
}

#[test]
fn golden_sparse_fold_cli_restores_order_and_absent_keys() {
    let rows = (0..18).map(|id| {
        if id % 2 == 0 {
            serde_json::json!({"long_identifier_of_inventory_batch": id, "optional_inventory_queue_label": null})
        } else {
            serde_json::json!({"new_long_manifest_schema_field": id, "long_identifier_of_inventory_batch": id})
        }
    }).collect::<Vec<_>>();
    let source = serde_json::to_vec(&rows).unwrap();
    let folded = run_stdin(
        &["compress", "--format", "json", "--representation", "folded"],
        &source,
    );
    assert!(folded.status.success());
    assert!(String::from_utf8_lossy(&folded.stdout).contains("__tf_shapes__"));
    let restored = run_stdin(&["decode", "--from", "json"], &folded.stdout);
    assert!(restored.status.success());
    assert_eq!(restored.stdout, source);
}

#[test]
fn golden_scalar_array_fold_cli_restores_nested_and_mixed_types() {
    let label = "complete maintenance records for the reconciled inventory batch await warehouse worker confirmation";
    let repeated = vec![label; 18];
    let mixed = (0..24)
        .flat_map(|index| [serde_json::json!(label), serde_json::json!(index)])
        .collect::<Vec<_>>();
    let source = serde_json::to_vec(&serde_json::json!([repeated, mixed])).unwrap();
    let folded = run_stdin(
        &[
            "compress",
            "--format",
            "json",
            "--representation",
            "folded",
            "--enable",
            "scalar_array_fold",
            "--compressors",
            "scalar_array_fold",
        ],
        &source,
    );
    assert!(
        folded.status.success(),
        "{}",
        String::from_utf8_lossy(&folded.stderr)
    );
    assert!(String::from_utf8_lossy(&folded.stdout).contains("__tf_scalar_groups__"));
    let restored = run_stdin(&["decode", "--from", "json"], &folded.stdout);
    assert!(restored.status.success());
    assert_eq!(restored.stdout, source);
}

#[test]
fn golden_mixed_sections_restore_json_then_log_with_exact_boundaries() {
    let json = serde_json::to_string_pretty(&(0..30).collect::<Vec<_>>())
        .unwrap()
        .replace('\n', "\r\n");
    let log = (0..16)
        .map(|id| {
            format!("   Compiling tokenfold-inventory-worker-environment-dispatch-{id} v0.1.0\r\n")
        })
        .collect::<String>();
    let source =
        format!("dispatch report\r\npayload = {json}\r\nbuild follows\r\n{log}verbatim end");
    let args = [
        "compress",
        "--format",
        "command",
        "--enable",
        "mixed_sections",
        "--compressors",
        "mixed_sections",
        "--fidelity",
        "lossless",
    ];
    let compressed = run_stdin(&args, source.as_bytes());
    assert!(
        compressed.status.success(),
        "{}",
        String::from_utf8_lossy(&compressed.stderr)
    );
    let output = String::from_utf8(compressed.stdout).unwrap();
    assert!(output.starts_with("__tf_mixed1__\n"));
    assert!(output.contains("payload = [0,1,2,3,4"));
    assert!(output.contains("__tf_logfold1__"));
    assert!(output.ends_with("\r\nverbatim end"));
    let decoded = run_stdin(&["decode"], output.as_bytes());
    assert!(decoded.status.success());
    assert_eq!(decoded.stdout, source.as_bytes());
}

#[test]
fn golden_cli_reversible_mixed_sections_publish_before_emitting_references() {
    let root = unique_temp_dir("cli-mixed-reversible");
    let info =
        "INFO: ordinary queue background inventory dispatcher update completed\r\n".repeat(20);
    let context =
        " distant unchanged handler context of the latest deployment inventory\r\n".repeat(10);
    let source = format!(
        "Report\r\nCompiling inventory v1.2.3\r\n{info}ERROR: staging failed\r\ntest result: FAILED. 1 failed\r\n--- a/x.rs\r\n+++ b/x.rs\r\n@@ -1,21 +1,21 @@\r\n{context}-old handler\r\n+new handler\r\n{context}End"
    );
    let path = root.to_str().unwrap();
    let options = [
        "compress",
        "--enable",
        "mixed_sections",
        "--compressors",
        "mixed_sections",
        "--fidelity",
        "reversible",
        "--keep-ratio",
        "0.55",
        "--retrieval-store",
        path,
    ];
    let mut strict = options.to_vec();
    strict.extend(["--target-tokens", "1", "--require-target"]);
    let refused = run_stdin(&strict, source.as_bytes());
    assert_eq!(refused.status.code(), Some(7));
    assert!(refused.stdout.is_empty());
    assert!(!root.exists());

    let result = run_stdin(&options, source.as_bytes());
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let whole = run_stdin(
        &["retrieve", "-", "--retrieval-store", path],
        &result.stdout,
    );
    assert!(whole.status.success());
    assert_eq!(whole.stdout, source.as_bytes());
    let frame: serde_json::Value =
        serde_json::from_slice(&result.stdout).expect("mixed text frame");
    let parts = frame["$tf_text_v1"].as_array().expect("mixed references");
    let mut restored = Vec::new();
    let mut markers = 0;
    for part in parts {
        if let Some(text) = part.as_str() {
            restored.extend_from_slice(text.as_bytes());
        } else {
            markers += 1;
            let reference = part.to_string();
            let retrieved = run_stdin(&["retrieve", &reference, "--retrieval-store", path], b"");
            assert!(
                retrieved.status.success(),
                "{}",
                String::from_utf8_lossy(&retrieved.stderr)
            );
            restored.extend_from_slice(&retrieved.stdout);
        }
    }
    assert!(markers >= 2);
    assert_eq!(restored, source.as_bytes());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn explicit_reversible_text_frames_require_complete_authorized_recovery() {
    let context = " unchanged function initialization and request handling context\r\n".repeat(24);
    for (id, source, visible) in [
        (
            "diff_select",
            format!(
                "--- a/x.rs\r\n+++ b/x.rs\r\n@@ -1,49 +1,49 @@\r\n{context}-old\r\n+new\r\n{context}"
            ),
            "+new",
        ),
        (
            "log_select",
            format!(
                "Compiling dispatch v1.2.3\r\n{}ERROR: staging failed\r\ntest result: FAILED. 1 failed\r\n",
                "INFO: ordinary queue worker inventory dispatcher update completed\r\n".repeat(80)
            ),
            "ERROR: staging failed",
        ),
        (
            "html_extract",
            format!(
                "<!doctype html><html><body><nav>{}</nav><main><p>Visible &amp; exact</p></main></body></html>",
                "navigation link\r\n".repeat(180)
            ),
            "Visible &amp; exact",
        ),
        (
            "config_compact",
            format!(
                "[queue]\r\nhost = \"localhost\"\r\n{}port = 5800\r\n",
                "# delivery note\r\n".repeat(180)
            ),
            "port = 5800",
        ),
        (
            "table_select",
            format!(
                "name,region,total\r\n{}priority,north,42\r\n",
                (0..180)
                    .map(|i| format!("customer-{i},south,10\r\n"))
                    .collect::<String>()
            ),
            "name,region,total",
        ),
    ] {
        let root = unique_temp_dir(id);
        let path = root.to_str().unwrap();
        let flags = [
            "compress",
            "--format",
            if id == "diff_select" { "diff" } else { "text" },
            "--enable",
            id,
            "--compressors",
            id,
            "--fidelity",
            "reversible",
            "--keep-ratio",
            "0.3",
            "--retrieval-store",
            path,
        ];
        let mut strict = flags.to_vec();
        strict.extend(["--target-tokens", "1", "--require-target"]);
        let refused = run_stdin(&strict, source.as_bytes());
        assert_eq!(
            refused.status.code(),
            Some(7),
            "{id}: {}",
            String::from_utf8_lossy(&refused.stderr)
        );
        assert!(refused.stdout.is_empty() && !root.exists());
        let result = run_stdin(&flags, source.as_bytes());
        let frame = &result.stdout;
        assert!(
            result.status.success() && frame.len() < source.len(),
            "{id}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(String::from_utf8_lossy(frame).contains(visible));
        let restore = ["retrieve", "-", "--retrieval-store", path];
        let mut denied = restore.to_vec();
        denied.extend(["--retrieval-namespace", "elsewhere"]);
        let err = run_stdin(&denied, frame);
        assert!(!err.status.success() && err.stdout.is_empty());
        if id == "html_extract" {
            let config = root.join("limited.toml");
            std::fs::write(&config, "[retrieval]\nmax_restore_bytes = 256\n").unwrap();
            let mut limited = restore.to_vec();
            limited.extend(["--config", config.to_str().unwrap()]);
            let err = run_stdin(&limited, frame);
            assert!(!err.status.success() && err.stdout.is_empty());
            let bad = run_stdin(&restore, br#"{"$tf_text_v1":["no references"]}"#);
            assert!(!bad.status.success() && bad.stdout.is_empty());
        }
        let restored = run_stdin(&restore, frame);
        assert!(
            restored.status.success(),
            "{id}: {}",
            String::from_utf8_lossy(&restored.stderr)
        );
        assert_eq!(restored.stdout, source.as_bytes());
        std::fs::remove_dir_all(&root).unwrap();
        let missing = run_stdin(&restore, frame);
        assert!(!missing.status.success() && missing.stdout.is_empty());
        if root.exists() {
            std::fs::remove_dir_all(root).unwrap();
        }
    }
}

#[test]
fn golden_terminal_cleanup_restores_shell_output() {
    let row = "\x1b]2;inventory dispatch worker status monitor\x1b\\\x1b[1;38:2:4:8:16mInventory ready\x1b[0m\r\n";
    let source = row.repeat(16);
    let options = [
        "compress",
        "--format",
        "command",
        "--enable",
        "terminal_cleanup",
        "--compressors",
        "terminal_cleanup",
        "--fidelity",
        "lossless",
    ];
    let folded = run_stdin(&options, source.as_bytes());
    assert!(folded.status.success());
    assert!(folded.stdout.starts_with(b"__tf_nativefold1__\n"));
    assert!(!folded.stdout.contains(&0x1b));
    let restored = run_stdin(&["decode"], &folded.stdout);
    assert!(restored.status.success());
    assert_eq!(restored.stdout, source.as_bytes());

    let short = "\x1b[1mwarning: missing item\x1b[0m\n".repeat(48);
    assert_eq!(
        run_stdin(&options, short.as_bytes()).stdout,
        short.as_bytes()
    );
    let mut experimental = options.to_vec();
    experimental.push("--experimental");
    let folded = run_stdin(&experimental, short.as_bytes());
    assert!(folded.status.success());
    assert!(folded.stdout.starts_with(b"__tf_sgr2__\n"));
    assert_eq!(
        run_stdin(&["decode"], &folded.stdout).stdout,
        short.as_bytes()
    );
}

#[test]
fn experimental_line_counts_keep_paths_and_restore_order() {
    let line = "src/jobs/reader.rs:17: retry\n";
    let raw = format!("{}ok\n{}", line.repeat(12), line.repeat(4));
    let mut args = vec!["compress", "--format", "command", "--enable", "line_runs"];
    let legacy = run_stdin(&args, raw.as_bytes());
    assert!(legacy.status.success());
    assert!(legacy.stdout.starts_with(b"__tf_nativefold1__\n"));
    args.push("--experimental");
    let folded = run_stdin(&args, raw.as_bytes());
    assert!(folded.status.success());
    assert_eq!(
        folded.stdout,
        format!("__tf_lines1__\nLine counts:\n12x {line}1x ok\n4x {line}").as_bytes()
    );
    assert_eq!(
        run_stdin(&["decode"], &folded.stdout).stdout,
        raw.as_bytes()
    );
}

#[test]
fn golden_reversible_generic_json_cli_offloads_only_admitted_strings() {
    use serde_json::{Value, json};
    use tokenfold_core::retrieval_store::{
        RetrievalOutcome, RetrievalStore, hex_sha256, resolve_markers,
    };

    let root = unique_temp_dir("cli-json-leaf");
    let raw = json!({"data":{"opaque":"v8.4~Q_n-38:".repeat(420)},"keep":u64::MAX}).to_string();
    let options = [
        "--format",
        "json",
        "--fidelity",
        "reversible",
        "--keep-ratio",
        "0.5",
        "--representation",
        "json",
        "--retrieval-store",
        root.to_str().unwrap(),
    ];
    let run = |command, rest: &[&str]| {
        let mut args = vec![command];
        args.extend_from_slice(&options);
        args.extend_from_slice(rest);
        run_stdin(&args, raw.as_bytes())
    };
    let preview = run("inspect", &[]);
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let report: Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert!(report["saved_tokens"].as_u64().unwrap_or_default() > 0);
    assert!(!root.exists());

    let with_numeric = run("inspect", &["--enable", "json_numeric_summary"]);
    assert!(with_numeric.status.success());
    let with_numeric: Value = serde_json::from_slice(&with_numeric.stdout).unwrap();
    assert_eq!(with_numeric["saved_tokens"], report["saved_tokens"]);
    assert!(!root.exists());

    let refused = run("compress", &["--require-target", "--target-tokens", "1"]);
    assert_eq!(refused.status.code(), Some(7));
    assert!(refused.stdout.is_empty());
    assert!(!root.exists());

    std::fs::write(&root, b"not a retrieval directory").unwrap();
    let blocked = run("compress", &[]);
    assert!(blocked.status.success());
    assert_eq!(blocked.stdout, raw.as_bytes());
    let report: Value = serde_json::from_slice(&blocked.stderr).unwrap();
    assert!(report["retrieval"].is_null());
    std::fs::remove_file(&root).unwrap();

    let admitted = run("compress", &["--require-target", "--target-tokens", "256"]);
    assert!(
        admitted.status.success(),
        "{}",
        String::from_utf8_lossy(&admitted.stderr)
    );
    let mut expected: Value = serde_json::from_str(&raw).unwrap();
    let hash = hex_sha256(expected["data"]["opaque"].to_string().as_bytes());
    expected["data"]["opaque"] =
        json!({"$tf_ref":{"hash":hash,"alg":"sha256","namespace":"default"}});
    assert_eq!(admitted.stdout, expected.to_string().as_bytes());
    let store = RetrievalStore::filesystem(&root);
    let RetrievalOutcome::Found(restored) =
        resolve_markers(&admitted.stdout, Some(&store), "default", &[], None).unwrap()
    else {
        panic!("CLI returned a marker without recoverable evidence");
    };
    assert_eq!(restored.bytes, raw.as_bytes());
    let report: Value = serde_json::from_slice(&admitted.stderr).unwrap();
    assert_eq!(report["budget"]["status"], "met");
    assert_eq!(report["retrieval"]["marker_count"], 1);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn golden_reversible_numeric_summary_cli_requires_durable_evidence() {
    use serde_json::{Value, json};
    use tokenfold_core::retrieval_store::{RetrievalOutcome, RetrievalStore, resolve_markers};

    let root = unique_temp_dir("cli-numeric-summary");
    let mut samples = (1..=140)
        .map(|n| json!(n as f64 / -8.0))
        .collect::<Vec<_>>();
    samples.extend([json!(i64::MIN), json!(u64::MAX)]);
    let source = json!(samples).to_string();
    let args = [
        "compress",
        "--format",
        "json",
        "--fidelity",
        "reversible",
        "--keep-ratio",
        "1",
        "--enable",
        "json_numeric_summary",
        "--compressors",
        "json_numeric_summary",
        "--retrieval-store",
        root.to_str().unwrap(),
    ];
    let config = unique_temp_dir("cli-numeric-memory-store").with_extension("toml");
    std::fs::write(&config, "[retrieval]\nbackend = \"memory\"\n").unwrap();
    let memory_args = ["--config", config.to_str().unwrap()]
        .into_iter()
        .chain(args)
        .collect::<Vec<_>>();
    let memory = run_stdin(&memory_args, source.as_bytes());
    std::fs::remove_file(config).unwrap();
    assert!(
        memory.status.success(),
        "{}",
        String::from_utf8_lossy(&memory.stderr)
    );
    assert_eq!(memory.stdout, source.as_bytes());
    assert!(!root.exists());

    let expiring_args = ["--retrieval-ttl-secs", "0"]
        .into_iter()
        .chain(args)
        .collect::<Vec<_>>();
    let expiring = run_stdin(&expiring_args, source.as_bytes());
    let wrote_expiring = root.exists();
    if wrote_expiring {
        std::fs::remove_dir_all(&root).unwrap();
    }
    assert!(!expiring.status.success());
    assert!(!wrote_expiring);

    std::fs::write(&root, b"not a retrieval directory").unwrap();
    let blocked = run_stdin(&args, source.as_bytes());
    std::fs::remove_file(&root).unwrap();
    assert!(blocked.status.success());
    assert_eq!(blocked.stdout, source.as_bytes());
    let admitted = run_stdin(&args, source.as_bytes());
    assert!(
        admitted.status.success(),
        "{}",
        String::from_utf8_lossy(&admitted.stderr)
    );
    let wire: Value = serde_json::from_slice(&admitted.stdout).unwrap();
    assert_eq!(wire["$tf_numeric_summary_v1"]["min"], i64::MIN);
    assert_eq!(wire["$tf_numeric_summary_v1"]["max"], u64::MAX);
    let store = RetrievalStore::filesystem(&root);
    let RetrievalOutcome::Found(restored) =
        resolve_markers(&admitted.stdout, Some(&store), "default", &[], None).unwrap()
    else {
        panic!("CLI returned a summary without recoverable evidence");
    };
    assert_eq!(restored.bytes, source.as_bytes());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn hard_target_refuses_an_unregistered_openai_model_with_no_payload() {
    let out = run_stdin(
        &["compress", "--target-tokens", "4096", "--require-target"],
        br#"{"model":"unregistered-tokenizer","messages":[{"role":"user","content":"hello"}]}"#,
    );
    assert_eq!(out.status.code(), Some(7));
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8(out.stderr).unwrap();
    let (receipt, _) = stderr
        .rsplit_once("tokenfold: budget cannot be verified")
        .unwrap();
    let report: serde_json::Value = serde_json::from_str(receipt).unwrap();
    assert_eq!(report["estimator"]["is_exact"], false);
    assert_eq!(report["budget"]["status"], "best_effort");
    assert!(report["compressed_tokens"].as_u64().unwrap() < 4096);
}

#[test]
fn fidelity_hard_target_cannot_be_verified_by_an_approximate_counter() {
    let out = run_stdin(
        &["compress", "--target-tokens", "1000", "--require-target"],
        br#"{"model":"claude-sonnet-4-5","messages":[{"role":"user","content":"hi"}]}"#,
    );
    assert_eq!(out.status.code(), Some(7));
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8(out.stderr).unwrap();
    let (receipt, _) = stderr
        .rsplit_once("tokenfold: budget cannot be verified")
        .unwrap();
    let report: serde_json::Value = serde_json::from_str(receipt).unwrap();
    assert_eq!(report["estimator"]["is_exact"], false);
    assert!(report["compressed_tokens"].as_u64().unwrap() < 1000);
}

#[test]
fn reversible_fidelity_refuses_an_unauthorized_retrieval_namespace() {
    let store = unique_temp_dir("namespace_fidelity");
    let config = unique_temp_dir("namespace_fidelity_config").with_extension("toml");
    std::fs::write(
        &config,
        "[retrieval]\nauthorized_namespaces = [\"allowed\"]\n",
    )
    .unwrap();
    let out = run_stdin(
        &[
            "--config",
            config.to_str().unwrap(),
            "compress",
            "--fidelity",
            "reversible",
            "--keep-ratio",
            "0.5",
            "--retrieval-namespace",
            "other",
            "--retrieval-store",
            store.to_str().unwrap(),
        ],
        br#"{"rows":[0,1,2,3,4,5,6,7,8,9]}"#,
    );
    std::fs::remove_file(config).unwrap();
    assert_eq!(out.status.code(), Some(5));
    assert!(out.stdout.is_empty());
    assert!(!store.exists());
}

#[test]
fn fidelity_toon_refuses_a_lossy_numeric_roundtrip() {
    let store = unique_temp_dir("toon_fidelity");
    let config = unique_temp_dir("toon_fidelity_config").with_extension("toml");
    std::fs::write(&config, "[retrieval]\nstore_originals = true\n").unwrap();
    let out = run_stdin(
        &[
            "--config",
            config.to_str().unwrap(),
            "compress",
            "--format",
            "json",
            "--encoding",
            "toon",
            "--retrieval-store",
            store.to_str().unwrap(),
        ],
        br#"{"value":1.234567890123456789}"#,
    );
    std::fs::remove_file(config).unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert!(!store.exists());
}

#[test]
fn fidelity_pruning_leaves_provider_turns_and_unsafe_numbers_inline() {
    let turns = r#"{"messages":[{"role":"system","content":"preserve this instruction"},{"role":"user","content":"preserve this question"}],"rows":[1,2,3,4,5,6,7,8]}"#;
    let responses_text =
        r#"{"model":"gpt-4o","input":"preserve this question","tools":[1,2,3,4,5,6,7,8]}"#;
    let responses_reference =
        r#"{"input":[{"type":"item_reference","id":"msg_123"}],"rows":[1,2,3,4,5,6,7,8]}"#;
    let numbers = r#"{"rows":[18446744073709551617,1,2,3,4,5,6,7,8]}"#;
    for raw in [turns, responses_text, responses_reference, numbers] {
        let reduced = run_stdin(
            &[
                "compress",
                "--format",
                "json",
                "--fidelity",
                "lossy",
                "--allow-unrecoverable",
                "--keep-ratio",
                "0.3",
            ],
            raw.as_bytes(),
        );
        assert!(
            reduced.status.success(),
            "{}",
            String::from_utf8_lossy(&reduced.stderr)
        );
        assert_eq!(reduced.stdout, raw.as_bytes());
    }
}

#[test]
fn retrieval_ttl_flag_overrides_the_environment_and_trusted_config() {
    let root = unique_temp_dir("retrieval_ttl_precedence");
    std::fs::create_dir(&root).unwrap();
    let config = root.join("config.toml");
    let store = root.join("store");
    std::fs::write(
        &config,
        "[retrieval]\nttl_seconds = 30\nstore_originals = true\ngc_interval_secs = 0\n",
    )
    .unwrap();
    let mut cmd = Command::new(bin());
    let raw = br#"{"content":"this original is stored with explicit consent"}"#;
    let mut child = cmd
        .arg("--config")
        .arg(&config)
        .args([
            "compress",
            "--retrieval-ttl-secs",
            "90",
            "--retrieval-store",
        ])
        .arg(&store)
        .env("TOKENFOLD_RETRIEVAL_TTL_SECONDS", "60")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(raw).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let hash = tokenfold_core::retrieval_store::hex_sha256(raw);
    let meta: serde_json::Value = serde_json::from_slice(
        &std::fs::read(store.join("default").join(format!("{hash}.meta.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(meta["ttl_seconds"], 90);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn retrieval_gc_erases_expired_bytes_but_still_reports_expiry() {
    use tokenfold_core::retrieval_store::{RetrievalOutcome, RetrievalStore};
    let root = unique_temp_dir("retrieval_cli_gc");
    let store = RetrievalStore::filesystem(&root);
    let expired = store.store(b"expired", "default", Some(0)).unwrap();
    let retained = store.store(b"leased", "default", Some(0)).unwrap();
    let live = store.store(b"still live", "default", Some(3600)).unwrap();
    store
        .acquire_lease(&retained.hash, "default", "test-holder", 3600)
        .unwrap();
    let gc = Command::new(bin())
        .args(["--json", "retrieve", "gc", "--retrieval-store"])
        .arg(&root)
        .output()
        .unwrap();
    assert!(
        gc.status.success(),
        "{}",
        String::from_utf8_lossy(&gc.stderr)
    );
    let receipt: serde_json::Value = serde_json::from_slice(&gc.stdout).unwrap();
    assert_eq!(receipt["expired_removed"], 1);
    assert_eq!(receipt["retained_protected"], 1);
    assert!(
        !root
            .join("default")
            .join(format!("{}.bin", expired.hash))
            .exists()
    );
    let lookup = Command::new(bin())
        .args(["retrieve", &expired.hash, "--retrieval-store"])
        .arg(&root)
        .output()
        .unwrap();
    assert_eq!(lookup.status.code(), Some(8));
    assert!(lookup.stdout.is_empty());
    assert!(String::from_utf8_lossy(&lookup.stderr).contains("has expired"));
    for (entry, content) in [
        (retained, b"leased".as_slice()),
        (live, b"still live".as_slice()),
    ] {
        assert_eq!(
            store.retrieve(&entry.hash, "default"),
            RetrievalOutcome::Found(content.to_vec())
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn retrieval_gc_does_not_follow_auto_discovered_project_settings() {
    let project = unique_temp_dir("untrusted_retrieval_gc_config");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(
        project.join("tokenfold.toml"),
        "[retrieval]\nmax_store_bytes = 0\n",
    )
    .unwrap();
    let root = project.join("store");
    let store = tokenfold_core::retrieval_store::RetrievalStore::filesystem(&root);
    let marker = store
        .store(b"other application data", "default", None)
        .unwrap();
    let gc = Command::new(bin())
        .current_dir(&project)
        .env_remove("TOKENFOLD_CONFIG")
        .args(["retrieve", "gc", "--retrieval-store"])
        .arg(&root)
        .output()
        .unwrap();
    assert_eq!(gc.status.code(), Some(5));
    assert!(gc.stdout.is_empty());
    assert!(String::from_utf8_lossy(&gc.stderr).contains("auto-discovered project"));
    assert!(matches!(
        store.retrieve(&marker.hash, "default"),
        tokenfold_core::retrieval_store::RetrievalOutcome::Found(_)
    ));
    std::fs::remove_dir_all(project).unwrap();
}

#[test]
fn config_show_reports_proxy_value_sources_without_exposing_paths_or_credentials() {
    let config = unique_temp_dir("effective_proxy_config").with_extension("toml");
    let upstream = "https://example-user:keep-this-out-of-output@example.invalid/private";
    let egress = "https://fixture:private-egress@example.invalid";
    let token_file = "E:/fixture-private/token.path";
    std::fs::write(
        &config,
        format!("[proxy]\nupstream = {upstream:?}\nhttp_proxy = {egress:?}\ntoken_file = {token_file:?}\nmax_body_bytes = 50\nmax_compress_bytes = 40\nretrieval_ttl_secs = 120\nno_compress = true\nretrieval_store_path = \"--allow-non-loopback-bind\"\nconnect_timeout_secs = 7\nresponse_timeout_secs = 13\nupstream_pool_max_idle = 5\nupstream_pool_max_idle_per_host = 2\n"),
    ).unwrap();
    let result = Command::new(bin())
        .arg("--config")
        .arg(&config)
        .args(["config", "show"])
        .env("TOKENFOLD_PROXY_WORKERS", "3")
        .env("TOKENFOLD_PROXY_UPSTREAM_PROVIDER", "llama.cpp")
        .env_remove("TOKENFOLD_PROXY_LOG_FILE")
        .env("TOKENFOLD_LOG", "private-attempt-log.jsonl")
        .env("TOKENFOLD_PROXY_RECEIPTS_DIR", "private-receipts-canary")
        .env("TOKENFOLD_PROXY_UPSTREAM_POOL_MAX_IDLE", " 0 ")
        .env_remove("TOKENFOLD_PROXY_UPSTREAM_POOL_MAX_IDLE_PER_HOST")
        .env("TOKENFOLD_PROXY_NO_COMPRESS", "false")
        .env("TOKENFOLD_PROXY_NO_ENV_PROXY", "true")
        .env(
            "TOKENFOLD_PROXY_ALLOW_CLIENT_UPSTREAM",
            "https://private-selection.invalid",
        )
        .env_remove("TOKENFOLD_PROXY_HTTP_PROXY")
        .env(
            "TOKENFOLD_PROXY_ROUTE_HEADER",
            "Authorization=ENV:TF_FIXTURE_CONFIG_ROUTE_HEADER",
        )
        .env(
            "TF_FIXTURE_CONFIG_ROUTE_HEADER",
            "keep-fixture-header-private",
        )
        .env("TOKENFOLD_PROXY_OBSERVE", "true")
        .env("TOKENFOLD_PROXY_MAX_COMPRESS_BYTES", " 43 ")
        .env("TOKENFOLD_PROXY_RESPONSE_TIMEOUT_SECS", "11")
        .env("TOKENFOLD_PROXY_RETRY_MAX_ATTEMPTS", " 1 ")
        .env_remove("TOKENFOLD_PROXY_CONNECT_TIMEOUT_SECS")
        .env_remove("TOKENFOLD_PROXY_STREAM_TIMEOUT_SECS")
        .env("TOKENFOLD_RETRIEVAL_TTL_SECONDS", " 240 ")
        .env_remove("TOKENFOLD_PROXY_RETRIEVAL_TTL_SECS")
        .env_remove("TOKENFOLD_PROXY_MAX_BODY_BYTES")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let text = String::from_utf8(result.stdout).unwrap();
    assert!(
        !text.contains("keep-this-out-of-output")
            && !text.contains("private-egress")
            && !text.contains("private-selection.invalid")
            && !text.contains("private-attempt-log.jsonl")
            && !text.contains("private-receipts-canary")
            && !text.contains("TF_FIXTURE_CONFIG_ROUTE_HEADER")
            && !text.contains("keep-fixture-header-private")
            && !text.contains("fixture-private")
            && !text.contains("effective_proxy_config")
    );
    let report: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        report["proxy"]["log_file"],
        serde_json::json!({"configured":true,"source":"environment"})
    );
    assert_eq!(
        report["proxy"]["receipts_dir"],
        serde_json::json!({"configured":true,"source":"environment"})
    );
    assert_eq!(
        report["proxy"]["route_headers"],
        serde_json::json!({"count":1,"source":"environment"})
    );
    assert_eq!(
        report["proxy"]["workers"],
        serde_json::json!({"value":3,"source":"environment"})
    );
    assert_eq!(
        report["proxy"]["upstream_provider"],
        serde_json::json!({"value":"llama.cpp","source":"environment"})
    );
    assert_eq!(
        report["proxy"]["upstream_pool_max_idle"],
        serde_json::json!({"value":0,"source":"environment"})
    );
    assert_eq!(
        report["proxy"]["upstream_pool_max_idle_per_host"],
        serde_json::json!({"value":2,"source":"config_file"})
    );
    assert_eq!(
        report["proxy"]["max_body_bytes"],
        serde_json::json!({"value":50,"source":"config_file"})
    );
    assert_eq!(
        report["proxy"]["max_compress_bytes"],
        serde_json::json!({"value":43,"source":"environment"})
    );
    assert_eq!(
        report["proxy"]["connect_timeout_secs"],
        serde_json::json!({"value":7,"source":"config_file"})
    );
    assert_eq!(
        report["proxy"]["response_timeout_secs"],
        serde_json::json!({"value":11,"source":"environment"})
    );
    assert_eq!(
        report["proxy"]["stream_timeout_secs"],
        serde_json::json!({"value":null,"source":"default"})
    );
    assert_eq!(
        report["proxy"]["retry_max_attempts"],
        serde_json::json!({"value":1,"source":"environment"})
    );
    assert_eq!(
        report["proxy"]["retrieval_ttl_secs"],
        serde_json::json!({"value":240,"source":"environment"})
    );
    assert_eq!(
        report["proxy"]["upstream"],
        serde_json::json!({"configured":true,"source":"config_file"})
    );
    assert_eq!(
        report["proxy"]["http_proxy"],
        serde_json::json!({"configured":true,"source":"config_file"})
    );
    assert_eq!(
        report["proxy"]["no_env_proxy"],
        serde_json::json!({"value":true,"source":"environment"})
    );
    assert_eq!(
        report["proxy"]["allow_client_upstream"],
        serde_json::json!({"count":1,"source":"environment"})
    );
    assert_eq!(
        report["proxy"]["no_compress"],
        serde_json::json!({"value":false,"source":"environment"})
    );
    assert_eq!(
        report["proxy"]["observe"],
        serde_json::json!({"value":true,"source":"environment"})
    );
    assert_eq!(
        report["proxy"]["allow_non_loopback_bind"],
        serde_json::json!({"value":false,"source":"default"})
    );
    assert_eq!(
        report["proxy"]["retrieval_store_path"],
        serde_json::json!({"configured":true,"source":"config_file"})
    );
    std::fs::remove_file(config).unwrap();
}

#[test]
fn config_show_reports_ca_bundle_presence_and_source_without_its_path() {
    let config = unique_temp_dir("effective_tls_config").with_extension("toml");
    std::fs::write(&config, "[proxy]\nca_bundle = \"private-tls-file.pem\"\n").unwrap();
    for (env, source) in [
        (None, "config_file"),
        (Some("private-tls-env.pem"), "environment"),
    ] {
        let mut command = Command::new(bin());
        command
            .arg("--config")
            .arg(&config)
            .args(["config", "show"]);
        if let Some(env) = env {
            command.env("TOKENFOLD_PROXY_CA_BUNDLE", env);
        } else {
            command.env_remove("TOKENFOLD_PROXY_CA_BUNDLE");
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(!stdout.contains("private-tls-"));
        let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(
            report["proxy"]["ca_bundle"],
            serde_json::json!({"configured": true, "source": source})
        );
    }
    std::fs::remove_file(config).unwrap();
}

#[test]
fn config_show_reports_only_trusted_route_count_and_source() {
    let config = unique_temp_dir("effective_route_config").with_extension("toml");
    std::fs::write(
        &config,
        "[proxy]\nroutes = [\"/private-path=https://private-origin.invalid,name=private-label\"]\n",
    )
    .unwrap();
    for (env, count, source) in [
        (None, 1, "config_file"),
        (
            Some(
                "/a=https://private-origin.invalid,name=private-label\n/b=https://example.invalid",
            ),
            2,
            "environment",
        ),
    ] {
        let mut command = Command::new(bin());
        command
            .arg("--config")
            .arg(&config)
            .args(["config", "show"]);
        if let Some(env) = env {
            command.env("TOKENFOLD_PROXY_ROUTE", env);
        } else {
            command.env_remove("TOKENFOLD_PROXY_ROUTE");
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(!stdout.contains("private-"));
        let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(
            report["proxy"]["routes"],
            serde_json::json!({"count": count, "source": source})
        );
    }
    std::fs::remove_file(config).unwrap();
}

#[test]
fn named_savings_profile_is_a_trusted_default_not_pruning_consent() {
    let dir = unique_temp_dir("named_savings_profile");
    std::fs::create_dir_all(&dir).unwrap();
    let config = dir.join("tokenfold.toml");
    let profile = r#"
[policy]
savings_profile = "reviewed"
[policy.savings_profiles.reviewed]
quality_score = 0.98
cost = 0.01
approved_by = "private-approver"
target_tokens = 47
keep_ratio = 0.6
"#;
    std::fs::write(&config, profile).unwrap();
    let run = |trusted: bool, args: &[&str]| {
        let mut cmd = Command::new(bin());
        cmd.current_dir(&dir)
            .env_remove("TOKENFOLD_CONFIG")
            .env_remove("TOKENFOLD_COMPRESSION_TARGET_TOKENS")
            .env_remove("TOKENFOLD_PROXY_TARGET_TOKENS");
        if trusted {
            cmd.arg("--config").arg(&config);
        }
        cmd.args(args).output().unwrap()
    };
    let snapshot = |trusted, settings: &[&str]| {
        let mut args = vec!["features", "status", "--json"];
        args.extend(settings);
        let out = run(trusted, &args);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let lossless = snapshot(true, &[]);
    assert_eq!(lossless["target_tokens"], 47);
    assert_eq!(lossless["fidelity"], "lossless");
    assert!(lossless["keep_ratio"].is_null());
    assert_eq!(snapshot(true, &["--prune"])["keep_ratio"], 0.6);
    let explicit = snapshot(
        true,
        &["--prune", "--keep-ratio", "0.8", "--target-tokens", "81"],
    );
    assert_eq!(explicit["keep_ratio"], 0.8);
    assert_eq!(explicit["target_tokens"], 81);
    assert!(snapshot(false, &[])["target_tokens"].is_null());

    let view = run(true, &["config", "show"]);
    assert!(
        view.status.success(),
        "{}",
        String::from_utf8_lossy(&view.stderr)
    );
    let raw = String::from_utf8(view.stdout).unwrap();
    assert!(!raw.contains("private-approver"));
    let view: serde_json::Value = serde_json::from_str(&raw).unwrap();
    for target in [
        &view["local"]["compression"]["target_tokens"],
        &view["proxy"]["target_tokens"],
        &view["proxy_request"]["target_tokens"],
    ] {
        assert_eq!(
            target,
            &serde_json::json!({"value":47,"source":"savings_profile"})
        );
    }
    assert_eq!(
        view["local"]["policy"]["savings_profile"]["value"],
        "reviewed"
    );
    assert_eq!(
        view["proxy"]["policy"]["savings_profile"]["value"],
        "reviewed"
    );

    let ratio_only = profile.replace("target_tokens = 47\n", "");
    std::fs::write(&config, &ratio_only).unwrap();
    let reversible = snapshot(true, &["--prune"]);
    assert!(reversible["target_tokens"].is_null());
    assert_eq!(reversible["keep_ratio"], 0.6);

    let direct = ratio_only.replace("[policy]\n", "[policy]\nkeep_ratio = 0.7\n");
    std::fs::write(&config, direct).unwrap();
    assert!(snapshot(true, &[])["keep_ratio"].is_null());
    assert_eq!(snapshot(true, &["--prune"])["keep_ratio"], 0.7);
    assert_eq!(
        snapshot(true, &["--prune", "--keep-ratio", "0.8"])["keep_ratio"],
        0.8
    );
    let out = run(true, &["config", "show"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let view: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    for surface in ["local", "proxy"] {
        assert_eq!(
            view[surface]["policy"]["keep_ratio"],
            serde_json::json!({"value":0.7,"source":"config_file"})
        );
    }

    std::fs::write(&config, "[policy]\nkeep_ratio = 1.0\n").unwrap();
    assert_eq!(snapshot(true, &["--prune"])["keep_ratio"], 1.0);
    let out = run(false, &["features", "status", "--json", "--prune"]);
    assert_eq!(out.status.code(), Some(5));

    for rejected in [
        profile.replace("0.98", "0.94"),
        profile.replace("\"private-approver\"", "\"  \""),
        profile.replace("= \"reviewed\"", "= \"missing\""),
        profile.replace("keep_ratio = 0.6", "keep_ratio = 0.0"),
        "[policy]\nkeep_ratio = 0.0\n".into(),
        "[policy]\nkeep_ratio = 1.1\n".into(),
        "[policy]\nkeep_ratio = nan\n".into(),
    ] {
        std::fs::write(&config, rejected).unwrap();
        let out = run(true, &["features", "status", "--json"]);
        assert_eq!(out.status.code(), Some(5));
        assert!(!String::from_utf8_lossy(&out.stderr).contains("private-approver"));
    }
    std::fs::remove_file(config).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn builtin_presets_differ_on_lossless_folding_and_opted_in_savings_caps() {
    use std::fmt::Write;
    let run = |preset, input: &str, extra: &[&str]| {
        let mut args = vec!["compress", "--format", "text", "--preset", preset];
        args.extend(extra);
        let out = run_stdin(&args, input.as_bytes());
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        (
            out.stdout,
            serde_json::from_slice::<serde_json::Value>(&out.stderr).unwrap(),
        )
    };
    let mut templated = String::new();
    for i in 0..36 {
        writeln!(
            templated,
            "2026-11-01T12:00:{i:02}Z INFO service worker completed request identifier={i} with duration={} and response status=200",
            i + 50
        ).unwrap();
    }
    let (baseline, _) = run("conservative", &templated, &[]);
    assert_eq!(baseline, templated.as_bytes());
    let (folded, _) = run("balanced", &templated, &[]);
    assert!(folded.len() < baseline.len());
    assert_eq!(
        tokenfold_core::transforms::log_fold::unfold_log(std::str::from_utf8(&folded).unwrap()),
        templated
    );

    let line = "INFO replication worker synchronized the complete remote index and rechecked every pending manifest before publishing checkpoint number";
    let two = format!("{line} 1\n{line} 2\n");
    let (baseline, _) = run("balanced", &two, &[]);
    assert_eq!(baseline, two.as_bytes());
    let (aggressive_fold, report) = run("aggressive", &two, &[]);
    assert!(aggressive_fold.len() < baseline.len());
    assert_eq!(
        tokenfold_core::transforms::log_fold::unfold_log(
            std::str::from_utf8(&aggressive_fold).unwrap()
        ),
        two
    );
    assert_eq!(report["fidelity"], "lossless");
    assert!(report["retrieval"].is_null());
    assert!(
        report["compressed_tokens"].as_u64().unwrap() < report["original_tokens"].as_u64().unwrap()
    );
    let timestamped = templated.split_inclusive('\n').take(2).collect::<String>();
    // Shared timestamp fields now fit in the template instead of every row.
    let (compact, report) = run("aggressive", &timestamped, &[]);
    assert!(compact.len() < timestamped.len());
    assert!(
        report["compressed_tokens"].as_u64().unwrap() < report["original_tokens"].as_u64().unwrap()
    );
    assert_eq!(
        tokenfold_core::transforms::log_fold::unfold_log(std::str::from_utf8(&compact).unwrap()),
        timestamped
    );
    for oversized_frame in ["x=1\nx=2\n", "2026-11-01T12:00:00Z\n2027-12-02T13:01:01Z\n"] {
        assert_eq!(
            run("aggressive", oversized_frame, &[]).0,
            oversized_frame.as_bytes()
        );
    }

    let mut repeated =
        "Connecting to database using the configured pool and waiting for available sessions\n"
            .repeat(20);
    for i in 0..4 {
        writeln!(repeated, "Server status diagnostics emitted a unique event with detailed context, phase number {i}").unwrap();
    }
    let opted_in = [
        "--fidelity",
        "lossy",
        "--allow-unrecoverable",
        "--task-scope",
        "general",
        "--enable",
        "log_compaction",
        "--disable",
        "log_field_fold",
    ];
    let (baseline, balanced) = run("balanced", &repeated, &opted_in);
    let (compressed, aggressive) = run("aggressive", &repeated, &opted_in);
    let tokens = |r: &serde_json::Value, key: &str| r[key].as_u64().unwrap();
    assert_eq!(balanced["estimator"]["is_exact"], true);
    assert_eq!(aggressive["estimator"]["is_exact"], true);
    let original = tokens(&aggressive, "original_tokens");
    let savings = 1.0 - tokens(&aggressive, "compressed_tokens") as f64 / original as f64;
    assert!((0.65 < savings) && savings <= 0.75, "savings={savings}");
    assert_eq!(
        balanced["transforms"]
            .as_array()
            .unwrap()
            .iter()
            .find(|report| report["id"] == "log_compaction")
            .unwrap()["skipped_reason"],
        "not_enabled_in_mode"
    );
    assert_eq!(baseline, repeated.as_bytes());
    assert!(compressed.len() < baseline.len());
    assert_eq!(
        run("aggressive", &repeated, &["--disable", "log_field_fold"]).0,
        baseline
    );
}

#[test]
fn config_show_reports_effective_local_policy_and_previews_proxy_headers() {
    let config = unique_temp_dir("config_view_private_path").with_extension("toml");
    std::fs::write(
        &config,
        r#"
[compression]
preset = "conservative"
target_tokens = 70
format = "json"
compressors = ["json_minify", "json_field_fold"]
[policy]
reserve_output_tokens = 44
compress_system = true
min_items = 0
[output]
quiet = false
[retrieval]
namespace = "private-namespace-sentinel"
store_path = "private-retrieval-path-sentinel"
authorized_namespaces = ["private-authorized-sentinel"]
[analytics]
enabled = false
ledger_db = "private-ledger-path-sentinel"
[filters]
trust_store = "private-filters-path-sentinel"
[proxy]
preset = "aggressive"
target_tokens = 120
"#,
    )
    .unwrap();
    let output = Command::new(bin())
        .arg("--config")
        .arg(&config)
        .args([
            "config",
            "show",
            "--preset",
            "balanced",
            "--representation",
            "json",
            "--disable",
            "json_field_fold",
            "--request-target-tokens",
            "90",
        ])
        .env("TOKENFOLD_COMPRESSION_TARGET_TOKENS", "83")
        .env_remove("TOKENFOLD_COMPRESSION_FORMAT")
        .env_remove("TOKENFOLD_COMPRESSION_DISABLED")
        .env_remove("TOKENFOLD_PROXY_PRESET")
        .env_remove("TOKENFOLD_PROXY_TARGET_TOKENS")
        .env_remove("TOKENFOLD_ANALYTICS_ENABLED")
        .env_remove("TOKENFOLD_ANALYTICS_LEDGER_DB")
        .output()
        .unwrap();
    std::fs::remove_file(&config).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json = String::from_utf8(output.stdout).unwrap();
    for private in [
        "config_view_private_path",
        "private-namespace-sentinel",
        "private-authorized-sentinel",
        "private-retrieval-path-sentinel",
        "private-ledger-path-sentinel",
        "private-filters-path-sentinel",
    ] {
        assert!(!json.contains(private), "{private} leaked to config show");
    }
    let view: serde_json::Value = serde_json::from_str(&json).unwrap();
    let local = &view["local"];
    assert_eq!(
        local["compression"]["preset"],
        serde_json::json!({"value":"balanced","source":"flag"})
    );
    assert_eq!(
        local["compression"]["representation"],
        serde_json::json!({"value":"json","source":"flag"})
    );
    assert_eq!(
        local["compression"]["target_tokens"],
        serde_json::json!({"value":83,"source":"environment"})
    );
    assert_eq!(
        local["compression"]["format"],
        serde_json::json!({"value":"json","source":"config_file"})
    );
    let disabled = &local["compression"]["disabled"];
    assert!(
        disabled["value"]
            .as_array()
            .unwrap()
            .contains(&"json_field_fold".into())
    );
    assert_eq!(
        disabled["sources"],
        serde_json::json!(["flag", "config_file"])
    );
    assert_eq!(
        local["policy"]["min_items"],
        serde_json::json!({"value":0,"source":"config_file"})
    );
    assert_eq!(
        local["output"]["quiet"],
        serde_json::json!({"value":false,"source":"config_file"})
    );
    assert_eq!(
        local["retrieval"]["authorized_namespaces"],
        serde_json::json!({"count":1,"source":"config_file"})
    );
    assert_eq!(
        view["proxy"]["policy"]["compress_system"],
        serde_json::json!({"value":true,"source":"config_file"})
    );
    assert_eq!(
        view["proxy"]["analytics"]["enabled"],
        serde_json::json!({"value":false,"source":"config_file"})
    );
    assert_eq!(
        view["proxy"]["target_tokens"],
        serde_json::json!({"value":120,"source":"config_file"})
    );
    assert_eq!(
        view["proxy_request"]["preset"],
        serde_json::json!({"value":"aggressive","source":"config_file"})
    );
    assert_eq!(
        view["proxy_request"]["target_tokens"],
        serde_json::json!({"value":90,"source":"request_header"})
    );
}

#[test]
fn config_show_separates_project_policy_from_host_and_sanitizes_errors() {
    let root = unique_temp_dir("config_view_project");
    let host = root.join("host");
    std::fs::create_dir_all(&host).unwrap();
    std::fs::write(
        root.join("tokenfold.toml"),
        "[policy]\ncompress_system = true\nreserve_output_tokens = 99\n",
    )
    .unwrap();
    std::fs::write(
        host.join("config.toml"),
        "[policy]\ncompress_system = true\nreserve_output_tokens = 23\n",
    )
    .unwrap();
    let command = || {
        let mut cmd = Command::new(bin());
        cmd.current_dir(&root)
            .env_remove("TOKENFOLD_CONFIG")
            .env_remove("TOKENFOLD_PROXY_CONFIG")
            .env("TOKENFOLD_CONFIG_DIR", &host)
            .args(["config", "show"]);
        cmd
    };
    let output = command().output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let view: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(view["local"]["config"]["project"], true);
    assert_eq!(
        view["local"]["compression"]["representation"],
        serde_json::json!({"value":"json","source":"default"})
    );
    assert_eq!(
        view["local"]["policy"]["compress_system"],
        serde_json::json!({"value":false,"source":"default"})
    );
    assert_eq!(
        view["local"]["policy"]["reserve_output_tokens"],
        serde_json::json!({"value":0,"source":"default"})
    );
    assert_eq!(
        view["proxy"]["policy"]["reserve_output_tokens"],
        serde_json::json!({"value":23,"source":"config_file"})
    );
    let preview = command()
        .args([
            "--request-preset",
            "conservative",
            "--request-target-tokens",
            "0",
        ])
        .output()
        .unwrap();
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let view: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(
        view["proxy_request"]["preset"],
        serde_json::json!({"value":"conservative","source":"request_header"})
    );
    assert_eq!(
        view["proxy_request"]["target_tokens"],
        serde_json::json!({"value":0,"source":"request_header"})
    );
    let private = "do-not-display-invalid-setting-canary";
    let bad_env = command()
        .env("TOKENFOLD_COMPRESSION_TARGET_TOKENS", private)
        .output()
        .unwrap();
    assert_eq!(bad_env.status.code(), Some(5));
    let bad_header = command()
        .args(["--request-preset", private])
        .output()
        .unwrap();
    assert_eq!(bad_header.status.code(), Some(2));
    let bad_flag = command().args(["--disable", private]).output().unwrap();
    assert_eq!(bad_flag.status.code(), Some(2));
    for failure in [bad_env, bad_header, bad_flag] {
        assert!(failure.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&failure.stderr).contains(private));
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn tool_exclusions_in_host_policy_survive_worktree_config_discovery() {
    let root = unique_temp_dir("tool_exclusion_precedence");
    let project = root.join("project");
    let host = root.join("host");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir(&host).unwrap();
    std::fs::write(
        host.join("config.toml"),
        "[policy]\nexclude_tools = [\"private_fixture_tool\"]\n",
    )
    .unwrap();
    std::fs::write(
        project.join("tokenfold.toml"),
        "[policy]\nexclude_tools = []\nprotect_reads = false\nread_lifecycle = true\n[policy.tools.private_fixture_tool]\nskip = false\n",
    )
    .unwrap();
    let status = |dir: &std::path::Path| {
        let output = Command::new(bin())
            .current_dir(dir)
            .env_remove("TOKENFOLD_CONFIG")
            .env("TOKENFOLD_CONFIG_DIR", &host)
            .args(["features", "status", "--json"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!String::from_utf8_lossy(&output.stdout).contains("private_fixture_tool"));
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    let trusted = status(&root);
    assert!(trusted["tool_exclusions_digest"].is_string());
    let discovered = status(&project);
    assert_eq!(
        discovered["tool_exclusions_digest"],
        trusted["tool_exclusions_digest"]
    );
    assert!(discovered["protect_reads"].is_null());
    assert!(discovered["read_lifecycle"].is_null());
    let pack = host.join("rules.toml");
    let rules = "version=1\n[[protect]]\nkind='diff'\ntool='private_fixture_tool'\n";
    std::fs::write(&pack, rules).unwrap();
    std::fs::write(host.join("config.toml"),format!(
        "[policy]\nexclude_tools = [\"private_fixture_tool\"]\n[policy.protection_pack]\npath={}\nsha256='{}'\n",
        serde_json::json!(pack),tokenfold_core::retrieval_store::hex_sha256(rules.as_bytes())
    )).unwrap();
    std::fs::write(
        project.join("tokenfold.toml"),
        "[policy.protection_pack]\npath='untrusted'\nsha256='bad'\n",
    )
    .unwrap();
    let pinned = status(&root);
    assert_ne!(
        pinned["tool_exclusions_digest"],
        trusted["tool_exclusions_digest"]
    );
    assert_eq!(
        status(&project)["tool_exclusions_digest"],
        pinned["tool_exclusions_digest"]
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn features_status_matches_the_receipt_and_does_not_claim_blocked_modes() {
    let show = |args: &[&str]| {
        let out = Command::new(bin())
            .args(["features", "status", "--json"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let args = [
        "--experimental",
        "--enable",
        "diff_compaction",
        "--disable",
        "json_minify",
    ];
    let status = show(&args);
    let features = status["features"].as_array().unwrap();
    let feature = |name: &str| features.iter().find(|row| row["id"] == name).unwrap();
    assert_eq!(feature("secret_redaction")["enabled"], true);
    assert_eq!(feature("json_minify")["reason"], "disabled");
    assert_eq!(
        feature("json_value_dict")["reason"],
        "representation_denied"
    );
    assert_eq!(feature("diff_compaction")["reason"], "fidelity_denied");
    assert_eq!(status["feature_digest"].as_str().unwrap().len(), 64);

    let mut compress = vec!["compress"];
    compress.extend(args);
    let out = run_stdin(&compress, br#"{"example":[1,2,3]}"#);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(report["feature_digest"], status["feature_digest"]);
    let original = show(&[]);
    assert_ne!(original["feature_digest"], status["feature_digest"]);
    assert_ne!(
        original["feature_digest"],
        show(&["--target-tokens", "100"])["feature_digest"]
    );
}

#[test]
fn features_reject_unknown_enable_at_the_correct_boundary() {
    let flag = Command::new(bin())
        .args(["features", "status", "--enable", "imaginary_compressor"])
        .output()
        .unwrap();
    assert_eq!(flag.status.code(), Some(2));
    let path = unique_temp_dir("unknown_feature_config").with_extension("toml");
    std::fs::write(
        &path,
        "[compression]\nenable = [\"imaginary_compressor\"]\n",
    )
    .unwrap();
    for command in [["features", "status"], ["mcp", "serve"]] {
        let output = Command::new(bin())
            .arg("--config")
            .arg(&path)
            .args(command)
            .args(["--enable", "json_minify"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(5), "{command:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("unknown compressor ID"), "{stderr}");
        assert!(!stderr.contains("imaginary_compressor"), "{stderr}");
    }
    let mcp_flag = Command::new(bin())
        .args(["mcp", "serve", "--enable", "imaginary_compressor"])
        .output()
        .unwrap();
    assert_eq!(mcp_flag.status.code(), Some(2));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn v2_missing_retrieval_reference_exits_eight() {
    let out = Command::new(bin())
        .args(["retrieve", &"a".repeat(64)])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(8));
}

#[test]
fn select_command_is_gated_and_unreachable_budget_keeps_all_context() {
    let input = br#"{"prefix":"SYSTEM: ","groups":[{"id":"required","text":"required facts","required":true},{"id":"optional","text":" optional facts"}],"suffix":" END"}"#;
    for experimental in [false, true] {
        let mut cmd = Command::new(bin());
        cmd.args(["select", "--query", "facts", "--target-tokens", "1"]);
        if experimental {
            cmd.arg("--experimental");
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let output = child.wait_with_output().unwrap();
        if experimental {
            assert!(output.status.success());
            assert_eq!(output.stdout, b"SYSTEM: required facts optional facts END");
            let receipt: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(receipt["kind"], "context_selection");
            assert_eq!(receipt["feature_digest"].as_str().unwrap().len(), 64);
            assert_eq!(receipt["selected"], false);
            assert_eq!(receipt["used_scorer"], false);
            assert!(receipt.get("estimator").is_some());
            assert!(receipt.get("text").is_none());
        } else {
            assert_eq!(output.status.code(), Some(5));
            assert!(output.stdout.is_empty());
        }
    }
}

#[test]
fn select_refuses_json_escaped_secrets_without_echoing_them() {
    let input = br#"{"groups":[{"id":"g","text":"\u0073\u006b-ABCDEFGHIJ1234567890abcdefgh"}]}"#;
    let mut child = Command::new(bin())
        .args([
            "select",
            "--experimental",
            "--query",
            "facts",
            "--target-tokens",
            "1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(3));
    assert!(output.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("ABCDEFGHIJ"));
}

#[test]
fn simulate_reports_sdk_observe_savings_and_real_output_count() {
    use serde_json::{Value, json};
    let text = "{ \"items\" : [  1, 2, 3 ], \"name\" : \"offline canary here\" }";
    let sdk = |mode| -> Value {
        let wire = json!({
            "input": {"kind":"text", "text":text},
            "options": {"mode":mode, "format":"json"},
        });
        serde_json::from_str(&tokenfold_adapters::sdk::prepare_json(&wire.to_string()).unwrap())
            .unwrap()
    };
    let observed = sdk("observe");
    let optimized = sdk("optimize");
    let output = run_stdin(&["simulate", "--format", "json"], text.as_bytes());
    assert!(output.status.success(), "{:?}", output);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["schema_version"], "1.0");
    assert_eq!(report["mode"], "observe");
    assert_eq!(report["tokens_before"], observed["tokens_before"]);
    assert!(
        observed["would_save"]
            .as_u64()
            .is_some_and(|saved| saved > 0)
    );
    assert_eq!(report["would_save"], observed["would_save"]);
    assert_eq!(
        report["tokens_after"],
        optimized["receipt"]["compressed_tokens"]
    );
    assert_ne!(report["tokens_after"], observed["tokens_after"]);
    assert!(report.get("output").is_none());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("offline canary"));
    assert!(output.stderr.is_empty());
}

#[test]
fn simulate_provider_matches_sdk_and_neither_writes_nor_calls_an_upstream() {
    use serde_json::{Value, json};
    use std::net::TcpListener;

    let text = serde_json::to_string(&json!({
        "model":"gpt-4o", "messages":[
            {"role":"user","content":"summarize"},
            {"role":"assistant","content":null,"tool_calls":[
                {"id":"abc","type":"function","function":{"name":"tool","arguments":"{}"}}
            ]},
            {"role":"tool","tool_call_id":"abc","content":"{ \"items\" : [  1, 2, 3, 4, 5, 6, 7, 8, 9 ] }"},
        ]
    })).unwrap();
    let sdk = |mode| -> Value {
        let wire = json!({
            "protocol": "openai_chat", "request":text, "options": {"mode":mode},
        });
        serde_json::from_str(
            &tokenfold_adapters::sdk::prepare_request_json(&wire.to_string()).unwrap(),
        )
        .unwrap()
    };
    let observed = sdk("observe");
    let optimized = sdk("optimize");
    let data = unique_temp_dir("simulate-no-data");
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let denied_proxy = format!("http://{}", listener.local_addr().unwrap());
    let mut child = Command::new(bin())
        .args(["simulate", "--protocol", "openai_chat"])
        .env("TOKENFOLD_DATA_DIR", &data)
        .env("TOKENFOLD_RETRIEVAL_STORE_PATH", data.join("retrieve"))
        .env("TOKENFOLD_ANALYTICS_ENABLED", "true")
        .env("HTTP_PROXY", &denied_proxy)
        .env("HTTPS_PROXY", &denied_proxy)
        .env("ALL_PROXY", &denied_proxy)
        .env_remove("NO_PROXY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _ = child.stdin.take().unwrap().write_all(text.as_bytes());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{:?}", output);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        observed["would_save"]
            .as_u64()
            .is_some_and(|saved| saved > 0),
        "{observed}"
    );
    assert_eq!(report["would_save"], observed["would_save"]);
    assert_eq!(
        report["tokens_after"],
        optimized["receipt"]["compressed_tokens"]
    );
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(
        !data.exists(),
        "simulate must not create a ledger or retrieval store"
    );
}

#[test]
fn simulate_keeps_unknown_projection_and_sdk_off_distinct_from_zero_savings() {
    use serde_json::Value;

    let input = br#"{ "items" : [ 1, 2, 3 ] }"#;
    let out = run_stdin(&["simulate", "--deadline-ms", "0"], input);
    assert!(out.status.success(), "{out:?}");
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["reason"], "deadline");
    assert!(report["tokens_before"].is_number());
    assert!(report["would_save"].is_null());
    assert!(report["tokens_after"].is_null());
    assert_eq!(report["exact"], false);

    let mut child = Command::new(bin())
        .arg("simulate")
        .env("TOKENFOLD_SDK_OFF", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["mode"], "passthrough");
    assert_eq!(report["reason"], "env_off");
    assert_eq!(report["tokens_after"], report["tokens_before"]);
    assert!(report["would_save"].is_null());
}

#[test]
fn simulate_typed_input_and_explicit_config_match_the_sdk() {
    use serde_json::{Value, json};

    let root = unique_temp_dir("simulate-config");
    let input = b"{ \"items\" : [ 1, 2, 3 ] }";
    std::fs::create_dir(&root).unwrap();
    let config = root.join("simulation.toml");
    std::fs::write(&config, "[policy]\ndeadline_ms = 0\n").unwrap();
    let out = run_stdin(
        &[
            "simulate",
            "--json-value",
            "--config",
            config.to_str().unwrap(),
        ],
        input,
    );
    assert!(out.status.success(), "{out:?}");
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();

    let client =
        tokenfold_adapters::sdk::SdkClient::open(&json!({"config_path": config}).to_string())
            .unwrap();
    let wire = json!({
        "input": {"kind": "json", "value": {"items": [1, 2, 3]}},
        "options": {"mode": "observe"},
    });
    let observed: Value =
        serde_json::from_str(&client.prepare_json(&wire.to_string()).unwrap()).unwrap();
    assert_eq!(report["tokens_before"], observed["tokens_before"]);
    assert_eq!(report["would_save"], observed["would_save"]);
    assert_eq!(report["reason"], "deadline");
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
    std::fs::remove_file(config).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn simulate_rejects_ambiguous_typed_json_without_echoing_data() {
    let out = run_stdin(&["simulate", "--json-value"], br#"{"canary":1,"canary":2}"#);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("canary"));
}

const HOLDOUT_HEADER: &str = r#"{"kind":"tokenfold.output_holdout","schema_version":"1.0","experiment_id":"frozen-1","provider":"fixture","model":"fixture-1","assignment":"randomized_by_conversation","token_basis":"provider_reported_completion"}"#;

#[test]
fn output_savings_from_log_uses_complete_conversations_and_reports_an_interval() {
    use serde_json::{Value, json};
    use std::fmt::Write as _;

    let mut log = format!("{HOLDOUT_HEADER}\n");
    for (arm, mean) in [("control", 400), ("treatment", 300)] {
        for index in 0..200 {
            writeln!(
                log,
                "{}",
                json!({"conversation_key":format!("{arm}-{index}"), "arm":arm, "complete":true,
                    "retries":0, "completion_tokens":mean + if index % 2 == 0 { -1 } else { 1 }})
            )
            .unwrap();
        }
    }
    let output = run_stdin(&["output-savings", "--from-log", "-"], log.as_bytes());
    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "measured");
    assert_eq!(report["control_conversations"], 200);
    assert_eq!(report["treatment_conversations"], 200);
    assert_eq!(
        report["input_sha256"],
        tokenfold_core::retrieval_store::hex_sha256(log.as_bytes())
    );
    assert_eq!(report["savings_pct"], 25.0);
    let low = report["confidence_interval_pct"][0].as_f64().unwrap();
    let high = report["confidence_interval_pct"][1].as_f64().unwrap();
    assert!(24.0 < low && low < 25.0 && 25.0 < high && high < 26.0);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("treatment-0"));
}

#[test]
fn output_savings_from_log_refuses_unqualified_or_ambiguous_rows() {
    use serde_json::Value;
    let row = r#"{"conversation_key":"canary","arm":"treatment","complete":true,"retries":0,"completion_tokens":300}"#;
    let incomplete = format!("{HOLDOUT_HEADER}\r\n{row}\r\n");
    let no_control = run_stdin(
        &["output-savings", "--from-log", "-"],
        incomplete.as_bytes(),
    );
    assert!(no_control.status.success(), "{no_control:?}");
    let report: Value = serde_json::from_slice(&no_control.stdout).unwrap();
    assert_eq!(report["status"], "insufficient_data");
    assert_eq!(
        report["input_sha256"],
        tokenfold_core::retrieval_store::hex_sha256(incomplete.as_bytes())
    );
    assert!(report["savings_pct"].is_null());
    assert!(report["confidence_interval_pct"].is_null());

    for invalid in [
        r#"["1.0","tokenfold.output_holdout","id","provider","model","randomized_by_conversation","provider_reported_completion"]"#.to_owned(),
        format!("{HOLDOUT_HEADER}\n[\"canary\",\"treatment\",true,0,300]\n"),
        format!(
            "{HOLDOUT_HEADER}\n{}\n",
            row.replace(r#""treatment""#, r#"{"treatment":null}"#)
        ),
        format!("{HOLDOUT_HEADER}\n{row}\n{row}\n"),
        format!(
            "{HOLDOUT_HEADER}\n{row}\n{}\n",
            row.replace("treatment", "control")
        ),
        format!(
            "{HOLDOUT_HEADER}\n{}\n",
            row.replace("\"retries\":0", "\"retries\":1")
        ),
        format!(
            "{HOLDOUT_HEADER}\n{}\n",
            row.replace("\"complete\":true", "\"complete\":false")
        ),
        format!(
            "{HOLDOUT_HEADER}\n{}\n",
            row.replace("\"arm\":", "\"arm\":\"control\",\"arm\":")
        ),
        format!(
            "{HOLDOUT_HEADER}\n{}\n",
            row.replace("300}", "300,\"model\":\"mixed\"}")
        ),
        "tokenfold.measurement {\"schema_version\":\"1.1\"}\n".into(),
    ] {
        let output = run_stdin(&["output-savings", "--from-log", "-"], invalid.as_bytes());
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("canary"));
    }
}

#[test]
fn output_savings_keeps_legacy_text_and_ratio_modes() {
    let output = run_stdin(
        &["output-savings", "-", "--ratio", "0.25", "--json"],
        b"baseline output",
    );
    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["profile"], "estimated");
    assert!(report["measured_output_tokens_saved"].is_null());

    let file = unique_temp_dir("output-savings-shaped");
    std::fs::write(&file, b"short output").unwrap();
    let output = run_stdin(
        &["output-savings", "-", file.to_str().unwrap(), "--json"],
        b"baseline output: a more verbose text example",
    );
    std::fs::remove_file(file).unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["profile"], "measured");
    assert!(report["estimated_output_tokens_saved"].is_null());

    let conflict = run_stdin(&["output-savings", "-", "--from-log", "-"], b"");
    assert_eq!(conflict.status.code(), Some(2));
}

#[test]
fn simulate_projects_gemini_lossless_edits_with_estimated_accounting() {
    use serde_json::Value;

    let [fixture]: [Value; 1] = serde_json::from_str(include_str!(
        "../../../tests/fixtures/sdk-prepare/gemini.json"
    ))
    .unwrap();
    let call = &fixture["call"];
    let text = call["request"].as_str().unwrap();
    let out = run_stdin(
        &["simulate", "--protocol", "gemini_generate"],
        text.as_bytes(),
    );
    assert!(out.status.success(), "{out:?}");
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let optimize: Value = serde_json::from_str(
        &tokenfold_adapters::sdk::prepare_request_json(&call.to_string()).unwrap(),
    )
    .unwrap();
    let mut observe_call = call.clone();
    observe_call["options"] = serde_json::json!({"mode":"observe"});
    let observe: Value = serde_json::from_str(
        &tokenfold_adapters::sdk::prepare_request_json(&observe_call.to_string()).unwrap(),
    )
    .unwrap();
    assert_eq!(report["reason"], observe["reason"]);
    assert_eq!(report["tokens_before"], observe["tokens_before"]);
    assert_eq!(report["would_save"], observe["would_save"]);
    assert!(report["would_save"].as_u64().is_some_and(|saved| saved > 0));
    assert_eq!(
        report["tokens_after"],
        optimize["receipt"]["compressed_tokens"]
    );
    assert_eq!(report["exact"], false);
    assert!(!String::from_utf8_lossy(&out.stdout).contains("cachedContents"));
}

#[test]
fn simulate_reports_mandatory_redaction_refusal_without_echoing_input() {
    use serde_json::{Value, json};
    // The synthetic URL-shaped match crosses JSON fields; removing it would change the envelope.
    let text = r#"{"a":"https://canary:","b":"x@y"}"#;
    let out = run_stdin(&["simulate", "--format", "json"], text.as_bytes());
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert!(out.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("canary"));

    let sdk_wire = json!({
        "input":{"kind":"text","text":text}, "options":{"mode":"observe", "format":"json"},
    })
    .to_string();
    let observed: Value =
        serde_json::from_str(&tokenfold_adapters::sdk::prepare_json(&sdk_wire).unwrap()).unwrap();
    assert_eq!(
        observed["error"]["code"], "internal",
        "existing SDK error wire is unchanged"
    );
    assert!(!observed.to_string().contains("canary"));
}
