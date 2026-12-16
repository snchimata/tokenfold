use std::{fs, path::PathBuf, process::Command};

// A concurrent fork can inherit a fixture's writable executable until exec (Linux ETXTBSY).
static FIXTURES: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("tokenfold update {label} {}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(fs::canonicalize(dir).unwrap())
    }

    fn command(&self, bin: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = Command::new(bin);
        command
            .current_dir(&self.0)
            .env_clear()
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("PATH", &self.0)
            .env("TOKENFOLD_DATA_DIR", self.0.join("data"))
            .env("TOKENFOLD_CONFIG_DIR", self.0.join("config"))
            .arg("update");
        // Avoid default.profraw in the checkout while retaining child coverage.
        if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
            command.env("LLVM_PROFILE_FILE", profile);
        }
        command
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn update_refuses_to_modify_a_checkout() {
    let _guard = FIXTURES.lock().unwrap();
    let root = Scratch::new("checkout");
    let output = root
        .command(env!("CARGO_BIN_EXE_tokenfold"))
        .arg("--yes")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(fs::read_dir(&root.0).unwrap().next().is_none());
}

#[cfg(unix)]
#[test]
fn update_native_is_explicit_pinned_and_fail_closed() {
    use std::os::unix::fs::PermissionsExt;

    let _guard = FIXTURES.lock().unwrap();
    let root = Scratch::new("native");
    let prefix = root.0.join(".local/share/tokenfold/install");
    let pair = prefix.join(concat!("v", env!("CARGO_PKG_VERSION")));
    fs::create_dir_all(&pair).unwrap();
    let cli = pair.join("tokenfold");
    fs::copy(env!("CARGO_BIN_EXE_tokenfold"), &cli).unwrap();
    let proxy = pair.join("tokenfold-proxy");
    fs::write(&proxy, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(proxy, fs::Permissions::from_mode(0o700)).unwrap();

    // Only these programs are on PATH. Neither lookup nor installation can reach a registry.
    let tools = root.0.join("tools");
    fs::create_dir(&tools).unwrap();
    let gh = tools.join("gh");
    std::os::unix::fs::symlink("/bin/bash", tools.join("bash")).unwrap();
    let installer = root.0.join("install.sh");
    let calls = root.0.join("calls");
    fs::write(
        &gh,
        r#"#!/bin/sh
printf 'query\n' >> "$HOME/calls"
printf '%s\n' "$FIXTURE_TAG"
exit "$FIXTURE_QUERY_EXIT"
"#,
    )
    .unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(
        &installer,
        r##"#!/bin/bash
set -eu
test "$#" = 2
printf 'install %s %s\n' "$1" "$2" >> "$HOME/calls"
exit "$FIXTURE_INSTALL_EXIT"
"##,
    )
    .unwrap();
    fs::set_permissions(&installer, fs::Permissions::from_mode(0o700)).unwrap();
    let run = |args: &[&str], tag: &str, query: &str, install: &str| {
        fs::write(&calls, "").unwrap();
        let result = root
            .command(&cli)
            .args(args)
            .env("PATH", &tools)
            .env("FIXTURE_TAG", tag)
            .env("FIXTURE_QUERY_EXIT", query)
            .env("FIXTURE_INSTALL_EXIT", install)
            .output()
            .unwrap();
        (result, fs::read_to_string(&calls).unwrap())
    };
    for args in [&[][..], &["--dry-run"]] {
        let (out, log) = run(args, "v9.9.9", "0", "0");
        assert!(out.status.success(), "{out:?}");
        assert!(log.is_empty());
    }
    for args in [
        &["--yes"][..],
        &["--yes", "--check"],
        &["--dry-run", "--yes"],
        &["--check", "--dry-run"],
        &["--yes", "--installer", "install.sh"],
    ] {
        let (out, log) = run(args, "v9.9.9", "0", "0");
        assert!(!out.status.success(), "{args:?}: {out:?}");
        assert!(log.is_empty(), "{args:?}: {log}");
    }
    let (out, log) = run(&["--check"], "v9.9.9", "0", "0");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(log, "query\n");
    let yes = ["--yes", "--installer", installer.to_str().unwrap()];
    for (tag, query) in [("v9.9.9\nv9.9.8", "0"), ("--help", "0"), ("v9.9.9", "1")] {
        let (out, log) = run(&yes, tag, query, "0");
        assert!(!out.status.success(), "{tag}: {out:?}");
        assert_eq!(log, "query\n");
    }
    for tag in ["v0.0.1", concat!("v", env!("CARGO_PKG_VERSION"))] {
        let (_, log) = run(&yes, tag, "0", "0");
        assert_eq!(log, "query\n");
    }
    for status in ["0", "1"] {
        let (out, log) = run(&yes, "v9.9.9", "0", status);
        assert_eq!(out.status.success(), status == "0", "{out:?}");
        assert_eq!(log, format!("query\ninstall v9.9.9 {}\n", prefix.display()));
    }
}

#[cfg(all(
    unix,
    any(target_os = "linux", target_os = "macos"),
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[test]
fn update_uses_the_owning_manager_and_exact_version() {
    use serde_json::json;
    use std::os::unix::fs::{PermissionsExt, symlink};
    let _guard = FIXTURES.lock().unwrap();
    let root = Scratch::new("managers");
    let v = env!("CARGO_PKG_VERSION");
    let prefix = root.0.join("prefix with spaces");
    let bin = prefix.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let log = root.0.join("log");
    let cargo = bin.join("tokenfold");
    fs::copy(env!("CARGO_BIN_EXE_tokenfold"), &cargo).unwrap();
    let id = format!("tokenfold-cli {v} (registry+https://github.com/rust-lang/crates.io-index)");
    fs::write(
        prefix.join(".crates2.json"),
        json!({"installs":{(id):{"bins":["tokenfold"]}}}).to_string(),
    )
    .unwrap();
    for manager in ["cargo", "npm"] {
        let script = root.0.join(manager);
        fs::write(
            &script,
            r#"#!/bin/sh
case "$1" in
  search) echo 'tokenfold-cli-tools = "15.0.0"'; echo 'tokenfold-cli = "9.1.2" # fixture';;
  view) echo '"9.1.2"';;
  install) printf '%s\n' "$@" > "$HOME/log";;
  *) exit 5;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(script, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let verify = |exe: &std::path::Path, channel: &str, expected: &[&str]| {
        let out = root
            .command(exe)
            .args(["--yes", "--json"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["channel"], channel);
        assert_eq!(report["latest"], "9.1.2");
        let args = fs::read_to_string(&log).unwrap();
        assert_eq!(args.lines().collect::<Vec<_>>(), expected);
    };
    let path = prefix.to_str().unwrap();
    verify(
        &cargo,
        "cargo",
        &[
            "install",
            "tokenfold-cli",
            "--registry",
            "crates-io",
            "--locked",
            "--version",
            "=9.1.2",
            "--root",
            path,
        ],
    );
    fs::remove_file(cargo).unwrap();
    let os = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };
    let name = format!("@tokenfold/cli-{os}-{arch}");
    let wrapper = prefix.join("lib/node_modules/tokenfold");
    let dep = wrapper.join("node_modules").join(&name);
    fs::create_dir_all(dep.join("bin")).unwrap();
    fs::create_dir_all(wrapper.join("bin")).unwrap();
    fs::write(
        wrapper.join("package.json"),
        json!({"name":"tokenfold","version":v,"optionalDependencies":{(&name):v}}).to_string(),
    )
    .unwrap();
    fs::write(
        dep.join("package.json"),
        json!({"name":name,"version":v}).to_string(),
    )
    .unwrap();
    fs::write(wrapper.join("bin/tokenfold.js"), "fixture").unwrap();
    symlink(wrapper.join("bin/tokenfold.js"), bin.join("tokenfold")).unwrap();
    let npm = dep.join("bin/tokenfold");
    fs::copy(env!("CARGO_BIN_EXE_tokenfold"), &npm).unwrap();
    verify(
        &npm,
        "npm",
        &[
            "install",
            "--global",
            "--ignore-scripts",
            "--prefix",
            path,
            "tokenfold@9.1.2",
        ],
    );
}
