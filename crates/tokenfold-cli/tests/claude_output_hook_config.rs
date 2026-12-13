use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

struct Project(PathBuf);

impl Project {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("tf-hook-{}-{now}-{id}", std::process::id()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn settings(&self) -> PathBuf {
        self.0.join(".claude/settings.local.json")
    }

    fn write_settings(&self, bytes: &[u8]) {
        let path = self.settings();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_tokenfold"))
            .current_dir(&self.0)
            .env("TOKENFOLD_DATA_DIR", self.0.join("data"))
            .env_remove("ENABLE_TOOL_SEARCH")
            .env_remove("ANTHROPIC_MODEL")
            .env_remove("ANTHROPIC_BASE_URL")
            .args(args)
            .output()
            .unwrap()
    }

    fn install(&self, extra: &[&str]) -> Output {
        let mut args = vec!["init", "--agent", "claude-code", "--output-hook"];
        args.extend_from_slice(extra);
        self.run(&args)
    }

    fn uninstall(&self) -> Output {
        self.run(&["uninit", "--agent", "claude-code", "--output-hook"])
    }

    fn hook_state(&self) -> PathBuf {
        let entries: Vec<_> = fs::read_dir(self.0.join("data/agent-config"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(entries.len(), 1);
        entries[0].clone()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "exit {:?}: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn vscode_claude_previews_routes_and_restores_project_settings_exactly() {
    let project = Project::new();
    let init = [
        "init",
        "--agent",
        "vscode-claude",
        "--1m",
        "--tool-search",
        "auto:20",
    ];
    let mut preview = init.to_vec();
    preview.push("--dry-run");
    assert_success(&project.run(&preview));
    assert_eq!(fs::read_dir(&project.0).unwrap().count(), 0);

    let original = b"{\r\n  \"env\": { \"KEEP\": \"yes\" }, \"permissions\": {}\r\n}\r\n";
    project.write_settings(original);
    assert_success(&project.run(&init));
    let installed = fs::read(project.settings()).unwrap();
    let settings: Value = serde_json::from_slice(&installed).unwrap();
    assert_eq!(
        settings["env"],
        json!({
            "KEEP": "yes",
            "ANTHROPIC_BASE_URL": "http://127.0.0.1:8787",
            "ANTHROPIC_MODEL": "sonnet[1m]",
            "ENABLE_TOOL_SEARCH": "auto:20"
        })
    );
    assert_eq!(settings["permissions"], json!({}));
    assert_success(&project.run(&init));
    assert_eq!(project.uninstall().status.code(), Some(5));
    assert_eq!(fs::read(project.settings()).unwrap(), installed);
    assert_success(&project.run(&["uninit", "--agent", "vscode-claude"]));
    assert_eq!(fs::read(project.settings()).unwrap(), original);
}

#[test]
fn vscode_claude_defaults_to_route_only_and_refuses_unowned_routes() {
    let project = Project::new();
    let init = ["init", "--agent", "vscode-claude"];
    let uninit = ["uninit", "--agent", "vscode-claude"];
    assert_success(&project.run(&init));
    let settings: Value = serde_json::from_slice(&fs::read(project.settings()).unwrap()).unwrap();
    assert_eq!(
        settings["env"],
        json!({"ANTHROPIC_BASE_URL": "http://127.0.0.1:8787"})
    );
    assert_success(&project.run(&uninit));
    assert!(!project.settings().exists());

    let original = br#"{"env":{"ANTHROPIC_BASE_URL":"https://example.invalid"}}"#;
    project.write_settings(original);
    assert!(!project.run(&init).status.success());
    assert_eq!(fs::read(project.settings()).unwrap(), original);

    assert_success(&project.install(&[]));
    let hook = fs::read(project.settings()).unwrap();
    assert_eq!(project.run(&uninit).status.code(), Some(5));
    assert_eq!(fs::read(project.settings()).unwrap(), hook);
    assert_success(&project.uninstall());
    assert_eq!(fs::read(project.settings()).unwrap(), original);
}

#[test]
fn vscode_claude_rejects_option_changes_and_drift_before_restoring_jsonc() {
    let project = Project::new();
    let init = ["init", "--agent", "vscode-claude"];
    for extra in [
        "--tool-search=auto:101",
        "--mcp",
        "--global",
        "--output-hook",
    ] {
        assert!(
            !project
                .run(&[init[0], init[1], init[2], extra])
                .status
                .success()
        );
    }
    assert!(
        !project
            .run(&["init", "--agent", "codex", "--1m"])
            .status
            .success()
    );
    assert!(!project.settings().exists());
    let original = br#"{ /* keep */ "env":{"ENABLE_TOOL_SEARCH":"auto",},}"#;
    project.write_settings(original);
    assert!(
        !project
            .run(&["init", "--agent", "vscode-claude", "--tool-search=false"])
            .status
            .success()
    );
    assert_success(&project.run(&init));
    let installed = fs::read(project.settings()).unwrap();
    assert!(
        !project
            .run(&["init", "--agent", "vscode-claude", "--1m"])
            .status
            .success()
    );
    assert!(!project.install(&[]).status.success());
    let edited = [installed.as_slice(), b" "].concat();
    project.write_settings(&edited);
    assert!(!project.run(&["uninit", "--all"]).status.success());
    assert_eq!(fs::read(project.settings()).unwrap(), edited);
    project.write_settings(&installed);
    assert_success(&project.run(&["uninit", "--all"]));
    assert_eq!(fs::read(project.settings()).unwrap(), original);
}

#[test]
fn claude_output_hook_missing_target_preview_creates_no_paths() {
    let project = Project::new();
    let preview = project.install(&["--dry-run", "--json"]);
    assert_success(&preview);
    let json: Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(json["dry_run"], true);
    assert!(
        json["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|change| change.as_str().unwrap().contains("hooks.PostToolUse"))
    );
    assert_eq!(fs::read_dir(&project.0).unwrap().count(), 0);
}

#[test]
fn claude_output_hook_preserves_preexisting_jsonc_hooks_and_mcp_exactly() {
    let project = Project::new();
    let original = r#"{
  /* keep project-local comment */
  "permissions": {"deny": ["Read(private\u0020notes)"]},
  "hooks": {
    "PreToolUse": [{"matcher":"Read","hooks":[{"type":"command","command":"existing pre"}]}],
    "PostToolUse": [{"matcher":"Bash","hooks":[{"type":"command","command":"existing post"}]}]
  }
}
"#;
    project.write_settings(original.as_bytes());
    let mcp = project.0.join(".mcp.json");
    let mcp_bytes = br#"{ "mcpServers":{ "other":{ "command":"existing-server" } } }"#;
    fs::write(&mcp, mcp_bytes).unwrap();

    assert_success(&project.install(&[]));
    let installed = fs::read_to_string(project.settings()).unwrap();
    let comment = "/* keep project-local comment */";
    assert!(installed.contains(comment));
    assert!(installed.contains(r#"Read(private\u0020notes)"#));
    assert!(
        installed.contains(
            r#"[{"matcher":"Read","hooks":[{"type":"command","command":"existing pre"}]}]"#
        )
    );
    let mut parsed: Value = serde_json::from_str(&installed.replace(comment, "")).unwrap();
    let post = parsed["hooks"]["PostToolUse"].as_array_mut().unwrap();
    let position = post
        .iter()
        .position(|group| group["hooks"][0]["args"] == json!(["hook", "claude-posttool"]))
        .unwrap();
    let owned = post.remove(position);
    assert_eq!(owned["matcher"], "Bash");
    assert_eq!(owned["hooks"].as_array().unwrap().len(), 1);
    assert_eq!(owned["hooks"][0]["type"], "command");
    assert_eq!(owned["hooks"][0]["timeout"], 2);
    assert!(Path::new(owned["hooks"][0]["command"].as_str().unwrap()).is_absolute());
    assert_eq!(
        parsed,
        serde_json::from_str::<Value>(&original.replace(comment, "")).unwrap()
    );

    assert_success(&project.install(&[]));
    assert_eq!(fs::read(project.settings()).unwrap(), installed.as_bytes());
    assert_success(&project.uninstall());
    assert_eq!(fs::read(project.settings()).unwrap(), original.as_bytes());
    assert_eq!(fs::read(&mcp).unwrap(), mcp_bytes);
}

#[test]
fn claude_output_hook_refuses_drift_and_preserves_recovery_state() {
    let project = Project::new();
    let original = b"{\n  \"includeCoAuthoredBy\": false\n}\n";
    project.write_settings(original);
    assert_success(&project.install(&[]));
    let installed = fs::read(project.settings()).unwrap();
    let state = project.hook_state();
    let manifest = fs::read(state.join("install.json")).unwrap();
    let mut edited = installed.clone();
    edited.extend_from_slice(b"\n ");
    project.write_settings(&edited);

    for output in [project.install(&["--dry-run"]), project.uninstall()] {
        assert_eq!(output.status.code(), Some(5), "{output:?}");
        assert_eq!(fs::read(project.settings()).unwrap(), edited);
        assert_eq!(fs::read(state.join("original")).unwrap(), original);
        assert_eq!(fs::read(state.join("install.json")).unwrap(), manifest);
    }

    project.write_settings(&installed);
    assert_success(&project.uninstall());
    assert_eq!(fs::read(project.settings()).unwrap(), original);
}

#[test]
fn claude_output_hook_uninit_preserves_target_and_backup_if_backup_stage_is_nonregular() {
    let project = Project::new();
    let original = b"{ \"env\": {\"EXAMPLE\":\"kept\"} }\n";
    project.write_settings(original);
    assert_success(&project.install(&[]));
    let installed = fs::read(project.settings()).unwrap();
    let state = project.hook_state();
    let manifest = fs::read(state.join("install.json")).unwrap();
    let stage = state.join("original.stage");
    fs::create_dir(&stage).unwrap();

    let refused = project.uninstall();
    assert_eq!(refused.status.code(), Some(5), "{refused:?}");
    assert_eq!(fs::read(project.settings()).unwrap(), installed);
    assert_eq!(fs::read(state.join("original")).unwrap(), original);
    assert_eq!(fs::read(state.join("install.json")).unwrap(), manifest);
    assert!(stage.is_dir());

    fs::remove_dir(&stage).unwrap();
    assert_success(&project.uninstall());
    assert_eq!(fs::read(project.settings()).unwrap(), original);
}

#[test]
fn claude_output_hook_resumes_interrupted_install_before_and_after_backup() {
    let project = Project::new();
    let original = b"{ \"env\": {\"EXAMPLE\":\"kept\"} }\n";
    project.write_settings(original);
    assert_success(&project.install(&[]));
    let installed = fs::read(project.settings()).unwrap();
    let state = project.hook_state();
    let backup = state.join("original");

    // Journal exists but neither backup nor target publication completed.
    fs::remove_file(&backup).unwrap();
    project.write_settings(original);
    assert_success(&project.install(&[]));
    assert_eq!(fs::read(&backup).unwrap(), original);
    assert_eq!(fs::read(project.settings()).unwrap(), installed);

    // Journal and backup exist; target-stage write completed but was never published.
    project.write_settings(original);
    let stage = project
        .0
        .join(".claude/settings.local.json.tokenfold-stage");
    fs::write(&stage, &installed).unwrap();
    assert_success(&project.install(&["--dry-run"]));
    assert_eq!(fs::read(&stage).unwrap(), installed);
    assert_eq!(fs::read(project.settings()).unwrap(), original);
    assert_success(&project.install(&[]));
    assert!(!stage.exists());
    assert_eq!(fs::read(project.settings()).unwrap(), installed);
    assert_success(&project.uninstall());
    assert_eq!(fs::read(project.settings()).unwrap(), original);
}

#[test]
fn claude_output_hook_refuses_unowned_match_and_uninit_all_removes_owned_entries_only() {
    let project = Project::new();
    let manual = serde_json::to_vec(&json!({"hooks":{"PostToolUse":[{
        "matcher":"Bash", "hooks":[{"type":"command", "command":"/user/tokenfold",
            "args":["hook","claude-posttool"]}]
    }]}}))
    .unwrap();
    project.write_settings(&manual);
    let refused = project.install(&["--dry-run"]);
    assert_eq!(refused.status.code(), Some(5), "{refused:?}");
    assert!(!project.0.join("data").exists());
    assert_success(&project.run(&["uninit", "--all"]));
    assert_eq!(fs::read(project.settings()).unwrap(), manual);

    fs::remove_file(project.settings()).unwrap();
    assert_success(&project.run(&["init", "--agent", "claude-code"]));
    assert_success(&project.install(&[]));
    assert!(project.0.join(".mcp.json").exists());
    assert!(project.settings().exists());
    assert_success(&project.run(&["uninit", "--all"]));
    assert!(!project.0.join(".mcp.json").exists());
    assert!(!project.settings().exists());
}

#[test]
fn claude_output_hook_refuses_non_directory_claude_parent() {
    let project = Project::new();
    let parent = project.0.join(".claude");
    fs::write(&parent, b"untouched").unwrap();
    let refused = project.install(&["--dry-run"]);
    assert_eq!(refused.status.code(), Some(5), "{refused:?}");
    assert_eq!(fs::read(parent).unwrap(), b"untouched");
    assert!(!project.0.join("data").exists());
}

#[test]
fn claude_output_hook_apply_refuses_escaped_duplicate_managed_keys() {
    for input in [
        br#"{"hooks":{},"\u0068ooks":{}}"#.as_slice(),
        br#"{"hooks":{"PostToolUse":[],"PostTool\u0055se":[]}}"#,
    ] {
        let project = Project::new();
        project.write_settings(input);
        let refused = project.install(&[]);
        assert_eq!(refused.status.code(), Some(5), "{refused:?}");
        assert_eq!(fs::read(project.settings()).unwrap(), input);
        assert!(
            !project
                .0
                .join(".claude/settings.local.json.tokenfold-stage")
                .exists()
        );
    }
}

#[cfg(unix)]
#[test]
fn claude_output_hook_does_not_follow_linked_claude_directory() {
    let project = Project::new();
    let outside = Project::new();
    let settings = outside.0.join("settings.local.json");
    fs::write(&settings, b"{}\n").unwrap();
    std::os::unix::fs::symlink(&outside.0, project.0.join(".claude")).unwrap();
    for output in [project.install(&["--dry-run"]), project.install(&[])] {
        assert_eq!(output.status.code(), Some(5), "{output:?}");
        assert_eq!(fs::read(&settings).unwrap(), b"{}\n");
    }
}

#[cfg(unix)]
#[test]
fn claude_output_hook_apply_refuses_linked_target_or_stage() {
    let outside = Project::new();
    let canary = outside.0.join("canary");
    fs::write(&canary, b"outside bytes must survive\n").unwrap();
    for name in ["settings.local.json", "settings.local.json.tokenfold-stage"] {
        let project = Project::new();
        let original = b"{ \"env\":{} }\n";
        project.write_settings(original);
        let link = project.0.join(".claude").join(name);
        let links_target = link == project.settings();
        if links_target {
            fs::remove_file(&link).unwrap();
        }
        std::os::unix::fs::symlink(&canary, &link).unwrap();

        let refused = project.install(&[]);
        assert_eq!(refused.status.code(), Some(5), "{name}: {refused:?}");
        assert_eq!(fs::read_link(&link).unwrap(), canary);
        assert_eq!(fs::read(&canary).unwrap(), b"outside bytes must survive\n");
        if !links_target {
            assert_eq!(fs::read(project.settings()).unwrap(), original);
        }
        assert!(!project.0.join("data").exists());
    }
}
