use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("tokenfold-tools-doctor-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn tool_file(dir: &Path, name: &str) -> PathBuf {
    dir.join(if cfg!(windows) {
        format!("{name}.CMD")
    } else {
        name.to_owned()
    })
}

fn candidate(dir: &Path, name: &str) {
    let path = tool_file(dir, name);
    let body = if cfg!(windows) {
        "@echo off\r\necho ran>ran-tool\r\n"
    } else {
        "#!/bin/sh\n: > ran-tool\n"
    };
    fs::write(&path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

fn doctor(dir: &Path, json: bool) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tokenfold"));
    cmd.current_dir(dir).env("PATH", dir).env("PATHEXT", ".CMD");
    if json {
        cmd.arg("--json");
    }
    cmd.args(["tools", "doctor"]).output().unwrap()
}

#[test]
fn reports_optional_tools_without_running_them() {
    let root = Scratch::new();
    let dir = &root.0;
    candidate(dir, "ast-grep");
    fs::create_dir(tool_file(dir, "difft")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = tool_file(dir, "scc");
        fs::write(&path, "not executable").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    #[cfg(windows)]
    fs::write(dir.join("scc.EXE"), "excluded by configured PATHEXT").unwrap();
    let output = doctor(dir, true);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
        serde_json::json!({"ast-grep": true, "difftastic": false, "scc": false})
    );

    fs::remove_dir(tool_file(dir, "difft")).unwrap();
    candidate(dir, "difft");
    candidate(dir, "scc");
    let output = doctor(dir, false);
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "ast-grep: found\ndifftastic (difft): found\nscc: found\n"
    );
    assert!(!dir.join("ran-tool").exists());
}
