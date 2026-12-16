use std::process::Command;

#[test]
fn warm_profile_preview_is_explicit_and_never_queries_a_manager() {
    let cli = env!("CARGO_BIN_EXE_tokenfold");
    let invoke = |args: &[&str]| {
        Command::new(cli)
            .args(args)
            .env_remove("TOKENFOLD_PORT")
            .output()
            .unwrap()
    };
    let preview = invoke(&[
        "launch",
        "claude",
        "--service-profile",
        "claude",
        "--dry-run",
    ]);
    assert!(preview.status.success(), "{:?}", preview.stderr);
    let json: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(json["service_profile"], "claude");
    assert_eq!(json["env"]["ANTHROPIC_BASE_URL"], "http://127.0.0.1:8787");

    let normal = invoke(&["launch", "claude", "--dry-run"]);
    let json: serde_json::Value = serde_json::from_slice(&normal.stdout).unwrap();
    assert!(json.get("service_profile").is_none());
    for args in [
        &[
            "launch",
            "codex",
            "--service-profile",
            "claude",
            "--dry-run",
        ][..],
        &[
            "launch",
            "claude",
            "--service-profile",
            "claude",
            "--stateless",
            "--dry-run",
        ],
        &[
            "launch",
            "claude",
            "--service-profile",
            "claude",
            "--upstream",
            "https://example.invalid",
            "--dry-run",
        ],
        &[
            "--config",
            "unused.toml",
            "launch",
            "claude",
            "--service-profile",
            "claude",
            "--dry-run",
        ],
    ] {
        let error = invoke(args);
        assert!(!error.status.success(), "{args:?}");
        assert!(error.stdout.is_empty(), "{args:?}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn missing_profile_never_spawns_the_agent_or_an_owned_proxy() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let root = std::env::temp_dir().join(format!(
        "tokenfold-profile-preview-{}",
        tokenfold_core::stats::generate_request_id()
    ));
    fs::create_dir(&root).unwrap();
    let called = root.join("called");
    for name in ["claude", "tokenfold-proxy"] {
        let fixture = root.join(name);
        fs::write(&fixture, format!("#!/bin/sh\n: > '{}'\n", called.display())).unwrap();
        fs::set_permissions(fixture, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let launcher = root.join("tokenfold");
    // Keep the proxy fixture beside the launcher without opening a fresh executable
    // for writing while the other preview test is spawning processes.
    let binary = env!("CARGO_BIN_EXE_tokenfold");
    if fs::hard_link(binary, &launcher).is_err() {
        fs::copy(binary, &launcher).unwrap();
    }
    let output = Command::new(&launcher)
        .args(["launch", "claude", "--service-profile", "claude"])
        .env_clear()
        .env("HOME", &root)
        .env("PATH", &root)
        .env("XDG_CONFIG_HOME", root.join("no-installed-unit"))
        .output()
        .unwrap();
    assert!(!called.exists());
    fs::remove_dir_all(root).unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("matching Claude service is not ready")
    );
}
