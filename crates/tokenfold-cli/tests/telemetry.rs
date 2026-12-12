use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use tokenfold_core::stats::now_unix;

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "tokenfold-telemetry-{}-{}-{}",
            std::process::id(),
            now_unix(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn command(&self, enabled: bool) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tokenfold"));
        command
            .current_dir(&self.0)
            .env("PATH", "")
            .env_remove("TOKENFOLD_CONFIG")
            .env("TOKENFOLD_CONFIG_DIR", self.0.join("absent-config"))
            .env("TOKENFOLD_DATA_DIR", self.0.join("absent-data"))
            .env("TOKENFOLD_ANALYTICS_ENABLED", enabled.to_string())
            .env(
                "TOKENFOLD_ANALYTICS_LEDGER_DB",
                self.0.join("private-ledger"),
            );
        command
    }

    fn ledger(&self, count: usize) {
        let mut rows = String::new();
        for i in 0..count {
            let row = json!({
                "request_id": format!("private-canary-{i}"), "timestamp": "2001-02-03T10:09:08Z",
                "surface": "proxy", "model": "private-canary-model", "route": "private-canary-route",
                "format": "text", "preset": "balanced", "status": "compressed",
                "original_tokens": 100, "compressed_tokens": 50, "saved_tokens": 50,
                "savings_pct": 50, "bypass_reason": null, "project_hash": "private-canary-project",
                "projected_saved_tokens": 999999
            });
            rows.push_str(&row.to_string());
            rows.push('\n');
        }
        std::fs::write(self.0.join("private-ledger"), rows).unwrap();
    }

    fn export(&self, enabled: bool, path: &Path) -> Output {
        self.command(enabled)
            .args(["telemetry", "export", "--anonymous", "--output"])
            .arg(path)
            .output()
            .unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn telemetry_show_does_not_read_or_create_the_ledger() {
    let sandbox = Sandbox::new();
    std::fs::create_dir(sandbox.0.join("private-ledger")).unwrap();
    let output = sandbox
        .command(true)
        .args(["--json", "telemetry", "show"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let output: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        output,
        json!({"automatic_upload": false, "local_analytics_enabled": true})
    );
    assert!(!sandbox.0.join("absent-data").exists());
    assert!(!sandbox.0.join("private-ledger.lock").exists());
}

#[test]
fn telemetry_exports_only_coarse_bands_and_never_overwrites() {
    let sandbox = Sandbox::new();
    sandbox.ledger(20);
    let ledger_before = std::fs::read(sandbox.0.join("private-ledger")).unwrap();
    let path = sandbox.0.join("export.json");
    let refused = sandbox
        .command(true)
        .args(["telemetry", "export", "--output"])
        .arg(&path)
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(2));
    assert!(!path.exists());
    let exported = sandbox.export(true, &path);
    assert!(exported.status.success(), "{exported:?}");
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        json!({"schema_version":"1.0", "activity":{"record_count_band":"20-99", "net_token_savings_band":"50-74%"}})
    );
    assert!(!String::from_utf8_lossy(&bytes).contains("private-canary"));
    assert!(!sandbox.export(true, &path).status.success());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(
        std::fs::read(sandbox.0.join("private-ledger")).unwrap(),
        ledger_before
    );
    assert!(!sandbox.0.join("private-ledger.lock").exists());
}

#[test]
fn telemetry_suppresses_small_samples_and_skips_disabled_analytics() {
    let sandbox = Sandbox::new();
    sandbox.ledger(19);
    let small = sandbox.0.join("small.json");
    let result = sandbox.export(true, &small);
    assert!(result.status.success(), "{result:?}");
    std::fs::remove_file(sandbox.0.join("private-ledger")).unwrap();
    std::fs::create_dir(sandbox.0.join("private-ledger")).unwrap();
    let disabled = sandbox.0.join("disabled.json");
    let result = sandbox.export(false, &disabled);
    assert!(result.status.success(), "{result:?}");
    let bytes = std::fs::read(disabled).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        json!({"schema_version":"1.0", "activity":null})
    );
    assert_eq!(std::fs::read(small).unwrap(), bytes);
}

#[test]
fn telemetry_refuses_malformed_or_oversized_ledgers_without_exporting() {
    let sandbox = Sandbox::new();
    let path = sandbox.0.join("export.json");
    let ledger = sandbox.0.join("private-ledger");
    std::fs::write(&ledger, "private-canary\n").unwrap();
    let result = sandbox.export(true, &path);
    assert!(!result.status.success());
    assert!(!String::from_utf8_lossy(&result.stderr).contains("private-canary"));
    assert!(!path.exists());
    std::fs::File::create(ledger)
        .unwrap()
        .set_len(16 * 1024 * 1024 + 1)
        .unwrap();
    assert!(!sandbox.export(true, &path).status.success());
    assert!(!path.exists());
}

#[test]
fn telemetry_cannot_create_a_report_at_reserved_ledger_names() {
    let sandbox = Sandbox::new();
    for name in [
        "private-ledger",
        "PRIVATE-LEDGER.LOCK",
        "private-ledger.gc.tmp",
    ] {
        let path = sandbox.0.join(name);
        assert!(!sandbox.export(true, &path).status.success());
        assert!(!path.exists());
    }
}
