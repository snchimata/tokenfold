use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Project(PathBuf);

impl Project {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "tf-codex-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("codex home")).unwrap();
        Self(root)
    }

    fn run(&self, action: &str, options: &[&str], success: bool) {
        let output = Command::new(env!("CARGO_BIN_EXE_tokenfold"))
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("CODEX_HOME", self.0.join("codex home"))
            .env("TOKENFOLD_DATA_DIR", self.0.join("data"))
            .env("TOKENFOLD_CONFIG_DIR", self.0.join("host"))
            .args([action, "--agent", "codex"])
            .args(options)
            .output()
            .unwrap();
        assert_eq!(
            output.status.success(),
            success,
            "{action} {options:?}: {output:?}"
        );
        for bytes in [&output.stdout, &output.stderr] {
            assert!(!String::from_utf8_lossy(bytes).contains("private-fixture"));
        }
    }

    fn ownership(&self) -> serde_json::Value {
        let output = Command::new(env!("CARGO_BIN_EXE_tokenfold"))
            .current_dir(&self.0)
            .env("CODEX_HOME", self.0.join("codex home"))
            .env("TOKENFOLD_DATA_DIR", self.0.join("data"))
            .env("TOKENFOLD_CONFIG_DIR", self.0.join("host"))
            .args(["doctor", "--agent", "codex", "--json"])
            .output()
            .unwrap();
        assert!(output.status.success());
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()["agent"]["installation"].clone()
    }

    fn local(&self) -> PathBuf {
        self.0.join(".codex/config.toml")
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn codex_preview_default_install_and_option_change() {
    let project = Project::new("preview");
    project.run("init", &["--dry-run", "--json"], true);
    assert!(!project.0.join(".codex").exists());
    assert!(!project.0.join("data").exists());
    project.run("init", &["--route"], false);
    assert!(!project.0.join(".codex").exists());
    project.run("init", &[], true);
    let installed = fs::read_to_string(project.local()).unwrap();
    assert_eq!(project.ownership()["project"], "managed");
    assert_eq!(installed.matches("# BEGIN tokenfold").count(), 1);
    assert_eq!(installed.matches("# END tokenfold").count(), 1);
    let doc: toml::Value = toml::from_str(&installed).unwrap();
    let server = &doc["mcp_servers"]["tokenfold"];
    assert!(Path::new(server["command"].as_str().unwrap()).is_absolute());
    assert_eq!(
        server["args"],
        toml::Value::try_from(["mcp", "serve"]).unwrap()
    );
    assert!(doc.get("openai_base_url").is_none() && doc.get("hooks").is_none());

    project.run("init", &["--mcp"], true);
    project.run("init", &["--mcp", "--route"], false);
    assert_eq!(fs::read_to_string(project.local()).unwrap(), installed);
    project.run("uninit", &[], true);
    assert!(!project.local().exists());
}

#[test]
fn codex_serena_companion_preserves_existing_servers_and_refuses_drift() {
    let project = Project::new("serena");
    let path = project.local();
    let options = ["--companion-mcp", "serena"];
    project.run("init", &["--companion-mcp", "serena", "--dry-run"], true);
    assert!(!path.exists() && !project.0.join("data").exists());

    fs::create_dir(path.parent().unwrap()).unwrap();
    let foreign = "[mcp_servers.serena]\ncommand='private-fixture'";
    fs::write(&path, foreign).unwrap();
    project.run("init", &options, false);
    assert_eq!(fs::read_to_string(&path).unwrap(), foreign);

    let original = "# user\r\n[mcp_servers.other]\r\ncommand='keep'";
    fs::write(&path, original).unwrap();
    project.run("init", &options, true);
    let installed = fs::read_to_string(&path).unwrap();
    let doc: toml::Value = toml::from_str(&installed).unwrap();
    let servers = &doc["mcp_servers"];
    assert_eq!(servers["other"]["command"].as_str(), Some("keep"));
    assert!(servers["tokenfold"].is_table());
    assert_eq!(servers["serena"]["command"].as_str(), Some("serena"));
    assert_eq!(
        servers["serena"]["args"],
        toml::Value::try_from([
            "start-mcp-server",
            "--context",
            "codex",
            "--project-from-cwd"
        ])
        .unwrap()
    );
    project.run("init", &options, true);
    assert_eq!(fs::read_to_string(&path).unwrap(), installed);
    let edited = installed.replace("start-mcp-server", "edited");
    fs::write(&path, &edited).unwrap();
    project.run("uninit", &[], false);
    assert_eq!(fs::read_to_string(&path).unwrap(), edited);
    fs::write(&path, installed).unwrap();
    project.run("uninit", &[], true);
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
}

#[test]
fn codex_global_install_is_scoped_and_restores_original_after_drift_recovery() {
    let project = Project::new("global");
    let global = project.0.join("codex home/config.toml");
    let original =
        "# private-fixture\r\nmodel = 'fixture'\r\n[mcp_servers.other]\r\ncommand = 'keep'";
    fs::write(&global, original).unwrap();
    let options = ["--global", "--mcp", "--route"];
    project.run("init", &options, true);
    project.run("init", &["--global", "--mcp"], false);
    assert!(!project.local().exists());
    let installed = fs::read_to_string(&global).unwrap();
    assert!(installed.contains(original));
    let doc: toml::Value = toml::from_str(&installed).unwrap();
    assert_eq!(doc["model_provider"].as_str(), Some("openai"));
    assert_eq!(
        doc["openai_base_url"].as_str(),
        Some("http://127.0.0.1:8787/v1")
    );
    assert!(doc["mcp_servers"].get("tokenfold").is_some());
    assert_eq!(
        doc["mcp_servers"]["other"]["command"].as_str(),
        Some("keep")
    );

    project.run("init", &[], true);
    let local = fs::read(project.local()).unwrap();
    let drift = format!("{installed}\n# user edit\n");
    fs::write(&global, &drift).unwrap();
    project.run("init", &options, false);
    project.run("uninit", &["--global"], false);
    assert_eq!(project.ownership()["global"], "drift");
    assert_eq!(fs::read_to_string(&global).unwrap(), drift);
    fs::write(&global, installed).unwrap();
    project.run("uninit", &["--global"], true);
    assert_eq!(fs::read_to_string(&global).unwrap(), original);
    assert_eq!(fs::read(project.local()).unwrap(), local);
}

#[test]
fn codex_refuses_unowned_settings_and_invalid_toml_without_disclosing_contents() {
    let project = Project::new("foreign");
    fs::create_dir(project.0.join(".codex")).unwrap();
    for original in [
        "[mcp_servers.tokenfold]\ncommand = 'private-fixture'",
        "openai_base_url = 'https://private-fixture.example/v1'",
        "# BEGIN tokenfold\n# private-fixture\n# END tokenfold",
        "invalid = [private-fixture",
    ] {
        let global = project.0.join("codex home/config.toml");
        fs::write(&global, original).unwrap();
        project.run("init", &["--global", "--mcp", "--route"], false);
        assert_eq!(fs::read_to_string(&global).unwrap(), original);
    }
}

#[test]
fn codex_session_hook_is_explicit_and_linux_only() {
    let project = Project::new("hook");
    project.run("init", &["--hook"], cfg!(target_os = "linux"));
    if cfg!(target_os = "linux") {
        let doc: toml::Value =
            toml::from_str(&fs::read_to_string(project.local()).unwrap()).unwrap();
        let hook = &doc["hooks"]["SessionStart"][0]["hooks"][0];
        assert_eq!(hook["type"].as_str(), Some("command"));
        let command = hook["command"].as_str().unwrap();
        assert!(command.contains("service ensure") && command.contains("--installed-only"));
        assert!(command.contains("--quiet"));
        assert!(doc.get("mcp_servers").is_none() && doc.get("openai_base_url").is_none());
        project.run("uninit", &[], true);
    }
    assert!(!project.local().exists());
}

#[cfg(target_os = "linux")]
#[test]
fn codex_user_hook_approval_is_not_unrelated_drift() {
    let project = Project::new("approval");
    let path = project.0.join("codex home/config.toml");
    let options = ["--global", "--hook"];
    for original in ["", "model=\"fixture\"\n[analytics]\nenabled=false\n"] {
        fs::write(&path, original).unwrap();
        project.run("init", &options, true);
        let installed = fs::read_to_string(&path).unwrap();
        let pos = if original.is_empty() {
            "# END tokenfold"
        } else {
            "[analytics]"
        };
        let approved = installed.replace(
            pos,
            &format!(
                "\n[hooks.state.\"{}:session_start:0:0\"]\ntrusted_hash = \"sha256:{}\"\n{pos}",
                path.display(),
                "a".repeat(64)
            ),
        );
        for invalid in [
            approved.replace(":0:0", ":0:1"),
            approved.replace("sha256:", "md5:"),
            format!("{approved}# unrelated\n"),
        ] {
            fs::write(&path, &invalid).unwrap();
            project.run("uninit", &["--global"], false);
            assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
        }
        fs::write(&path, &approved).unwrap();
        assert_eq!(project.ownership()["global"], "managed");
        project.run("init", &options, true);
        assert_eq!(fs::read_to_string(&path).unwrap(), approved);
        project.run("uninit", &["--global"], true);
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
    }
}

#[cfg(unix)]
#[test]
fn codex_rejects_linked_settings_directory_or_file() {
    use std::os::unix::fs::symlink;
    let project = Project::new("linked");
    let home = project.0.join("codex home");
    let file = home.join("config.toml");
    fs::write(&file, "# private-fixture").unwrap();
    let local = project.0.join(".codex");
    symlink(&home, &local).unwrap();
    project.run("init", &[], false);
    assert_eq!(fs::read_link(&local).unwrap(), home);
    fs::remove_file(&local).unwrap();
    fs::create_dir(local).unwrap();
    symlink(&file, project.local()).unwrap();
    project.run("init", &[], false);
    assert_eq!(fs::read_link(project.local()).unwrap(), file);
    assert_eq!(fs::read_to_string(file).unwrap(), "# private-fixture");
}
