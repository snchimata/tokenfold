use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const HOSTS: [(&str, &str, &str); 8] = [
    ("cursor", ".cursor/mcp.json", "mcpServers"),
    ("roo", ".roo/mcp.json", "mcpServers"),
    ("vscode", ".vscode/mcp.json", "servers"),
    ("zed", ".zed/settings.json", "context_servers"),
    ("gemini", ".gemini/settings.json", "mcpServers"),
    ("qwen", ".qwen/settings.json", "mcpServers"),
    ("kilo", ".kilo/kilo.jsonc", "mcp"),
    ("opencode", ".opencode/opencode.json", "mcp"),
];

struct Project(PathBuf);

impl Project {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "tf-mcp-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn run(&self, args: &[&str], success: bool) -> Vec<u8> {
        let out = Command::new(env!("CARGO_BIN_EXE_tokenfold"))
            .current_dir(&self.0)
            .env("PATH", self.0.join("no-executables"))
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("CODEX_HOME", self.0.join("codex-home"))
            .env("TOKENFOLD_DATA_DIR", self.0.join("data"))
            .env("TOKENFOLD_CONFIG_DIR", self.0.join("host"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.success(), success, "{args:?}: {out:?}");
        for bytes in [&out.stdout, &out.stderr] {
            assert!(!String::from_utf8_lossy(bytes).contains("private-canary"));
        }
        out.stdout
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn mcp_hosts_preview_install_reinstall_and_undo_all() {
    let project = Project::new("hosts");
    for (agent, _, _) in HOSTS {
        project.run(&["init", "--agent", agent, "--mcp", "--dry-run"], true);
        project.run(&["init", "--agent", agent], false);
    }
    assert_eq!(fs::read_dir(&project.0).unwrap().count(), 0);

    for (agent, file, key) in HOSTS {
        let path = project.0.join(file);
        let init = ["init", "--agent", agent, "--mcp"];
        project.run(&init, true);
        let bytes = fs::read(&path).unwrap();
        let doc: Value = serde_json::from_slice(&bytes).unwrap();
        match agent {
            "kilo" => assert_eq!(doc["$schema"], "https://app.kilo.ai/config.json"),
            "qwen" => assert_eq!(doc["$version"], 4),
            "opencode" => assert_eq!(doc["$schema"], "https://opencode.ai/config.json"),
            _ => {}
        }
        let server = &doc[key]["tokenfold"];
        let cmd = if key == "mcp" {
            assert_eq!(server["type"], "local");
            let command = server["command"].as_array().unwrap();
            assert_eq!(command[1..], [json!("mcp"), json!("serve")]);
            &command[0]
        } else {
            if agent == "vscode" {
                assert_eq!(server["type"], "stdio");
            }
            assert_eq!(server["args"], json!(["mcp", "serve"]));
            &server["command"]
        };
        assert_eq!(
            Path::new(cmd.as_str().unwrap()).file_stem().unwrap(),
            "tokenfold"
        );
        project.run(&init, true);
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    let foreign = project.0.join(".mcp.json");
    let original = br#"{"mcpServers":{"tokenfold":{"command":"private-canary"}}}"#;
    fs::write(&foreign, original).unwrap();
    project.run(&["uninit", "--all"], true);
    assert_eq!(fs::read(&foreign).unwrap(), original);
    for (_, file, _) in HOSTS {
        assert!(!project.0.join(file).exists(), "{file}");
    }
}

#[test]
fn mcp_hosts_detect_is_read_only_and_ignores_empty_directories() {
    let project = Project::new("detect");
    fs::create_dir(project.0.join(".cursor")).unwrap();
    for (_, file, _) in &HOSTS[1..] {
        let path = project.0.join(file);
        fs::create_dir(path.parent().unwrap()).unwrap();
        fs::write(path, b"{\"private-canary\":true}\n").unwrap();
    }
    let bytes = project.run(&["init", "--detect", "--json"], true);
    let doc: Value = serde_json::from_slice(&bytes).unwrap();
    let agents = doc["agents"].as_array().unwrap();
    assert!(!agents.contains(&json!("cursor")));
    for (agent, file, _) in &HOSTS[1..] {
        assert!(agents.contains(&json!(agent)), "{agent}: {agents:?}");
        assert_eq!(
            fs::read(project.0.join(file)).unwrap(),
            b"{\"private-canary\":true}\n"
        );
    }
    let filtered = project.run(&["init", "--detect", "--agent", "gemini", "--json"], true);
    assert_eq!(
        serde_json::from_slice::<Value>(&filtered).unwrap()["agents"],
        json!(["gemini"])
    );
    project.run(&["init", "--detect", "--mcp"], false);
    assert!(!project.0.join("data").exists());
    assert!(!project.0.join(".cursor/mcp.json").exists());
}

#[test]
fn mcp_hosts_refuse_foreign_entries_and_drift_and_restore_exact_bytes() {
    let project = Project::new("restore");
    for (agent, file, key) in HOSTS {
        let path = project.0.join(file);
        fs::create_dir(path.parent().unwrap()).unwrap();
        let init = ["init", "--agent", agent, "--mcp"];
        let undo = ["uninit", "--agent", agent];
        let foreign = json!({key: {"tokenfold": {"command": "private-canary"}}}).to_string();
        fs::write(&path, &foreign).unwrap();
        project.run(&init, false);
        assert_eq!(fs::read_to_string(&path).unwrap(), foreign);

        let original =
            format!("{{\r\n  \"{key}\": {{\"other\": {{\"name\": \"private-canary\"}}}}\r\n}}\r\n");
        fs::write(&path, &original).unwrap();
        project.run(&init, true);
        let installed = fs::read_to_string(&path).unwrap();
        let doc: Value = serde_json::from_str(&installed).unwrap();
        assert_eq!(doc[key]["other"]["name"], "private-canary");
        assert!(doc.get("$schema").is_none() && doc.get("$version").is_none());
        let changed = installed.replace("private-canary", "other-edit");
        fs::write(&path, &changed).unwrap();
        project.run(&undo, false);
        assert_eq!(fs::read_to_string(&path).unwrap(), changed);
        fs::write(&path, installed).unwrap();
        project.run(&undo, true);
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
    }
}

#[cfg(unix)]
#[test]
fn mcp_hosts_refuse_linked_directory_and_file() {
    use std::os::unix::fs::symlink;
    let project = Project::new("linked");
    let outside = Project::new("outside");
    let canary = outside.0.join("mcp.json");
    fs::write(&canary, b"{}\n").unwrap();
    symlink(&outside.0, project.0.join(".cursor")).unwrap();
    fs::create_dir(project.0.join(".vscode")).unwrap();
    symlink(&canary, project.0.join(".vscode/mcp.json")).unwrap();
    for agent in ["cursor", "vscode"] {
        project.run(&["init", "--agent", agent, "--mcp", "--dry-run"], false);
        project.run(&["init", "--agent", agent, "--mcp"], false);
    }
    assert_eq!(fs::read(canary).unwrap(), b"{}\n");
}
#[test]
fn mcp_hosts_refuse_to_shadow_an_alternate_project_configuration() {
    let project = Project::new("alternate");
    for (agent, alternate, managed) in [
        ("opencode", "opencode.jsonc", ".opencode/opencode.json"),
        ("kilo", ".kilo/kilo.json", ".kilo/kilo.jsonc"),
    ] {
        let path = project.0.join(alternate);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"{}\n").unwrap();
        project.run(&["init", "--agent", agent, "--mcp"], false);
        assert!(!project.0.join(managed).exists());
        assert_eq!(fs::read(path).unwrap(), b"{}\n");
    }
}

#[test]
fn grok_build_installs_only_project_stdio_toml_and_refuses_drift() {
    let project = Project::new("grok-build");
    let path = project.0.join(".grok/config.toml");
    let init = ["init", "--agent", "grok-build"];
    let undo = ["uninit", "--agent", "grok-build"];
    project.run(&["init", "--agent", "grok-build", "--dry-run"], true);
    assert_eq!(fs::read_dir(&project.0).unwrap().count(), 0);
    for flag in [
        "--route",
        "--global",
        "--hook",
        "--output-hook",
        "--companion-mcp=serena",
    ] {
        project.run(&[init[0], init[1], init[2], flag], false);
    }
    project.run(&init, true);
    let data = fs::read_to_string(&path)
        .unwrap()
        .parse::<toml::Table>()
        .unwrap();
    let server = &data["mcp_servers"]["tokenfold"];
    assert!(Path::new(server["command"].as_str().unwrap()).is_absolute());
    assert_eq!(
        server["args"],
        toml::Value::Array(vec!["mcp".into(), "serve".into()])
    );
    assert_eq!(data.len(), 1);
    project.run(&["init", "--agent", "grok-build", "--mcp"], true);
    project.run(&["uninit", "--all"], true);
    assert!(!path.exists());

    let foreign = "[mcp_servers.tokenfold]\ncommand = 'private-canary'\n";
    fs::write(&path, foreign).unwrap();
    project.run(&init, false);
    assert_eq!(fs::read_to_string(&path).unwrap(), foreign);
    let original = "# private-canary\r\n[mcp_servers.other]\r\ncommand = 'other'\r\n";
    fs::write(&path, original).unwrap();
    project.run(&init, true);
    let installed = fs::read_to_string(&path).unwrap();
    assert!(installed.ends_with(original));
    let changed = format!("{installed}# edited\n");
    fs::write(&path, &changed).unwrap();
    project.run(&undo, false);
    assert_eq!(fs::read_to_string(&path).unwrap(), changed);
    fs::write(&path, installed).unwrap();
    project.run(&undo, true);
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
}
