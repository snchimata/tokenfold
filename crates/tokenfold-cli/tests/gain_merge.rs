use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use tokenfold_core::stats::{format_unix_timestamp, now_unix};

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "tokenfold-gain-{}-{}-{}",
            std::process::id(),
            now_unix(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn write(&self, name: &str, contents: impl AsRef<[u8]>) -> PathBuf {
        let file = self.0.join(name);
        fs::write(&file, contents).unwrap();
        file
    }

    fn snapshot(&self, name: &str, scope: &str, window: &str, records: &[Value]) -> PathBuf {
        let ledger = format!("{name}.db");
        let ledger = self.write(
            &ledger,
            records
                .iter()
                .map(|row| format!("{row}\n"))
                .collect::<String>(),
        );
        let ledger = ledger.to_string_lossy().replace('\\', "/");
        let config = self.write(
            &format!("{name}.toml"),
            format!("[analytics]\nenabled = true\nledger_db = {ledger:?}\n"),
        );
        let output = cli()
            .arg("--config")
            .arg(config)
            .args(["--json", "gain", "--scope", scope, "--since", window])
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output);
        assert_eq!(read_json(&output)["requests"], records.len());
        self.write(name, output.stdout)
    }

    fn merge(&self, left: &Path, right: &Path, extra: &[&str]) -> Output {
        // A merge must not resolve config or implicitly append a third, local ledger.
        cli()
            .arg("--config")
            .arg(self.0.join("missing.toml"))
            .args(["gain", "--merge"])
            .arg(left)
            .arg(right)
            .args(extra)
            .output()
            .unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_tokenfold"))
}

fn read_json(output: &Output) -> Value {
    assert!(output.status.success(), "{:?}", output);
    serde_json::from_slice(&output.stdout).unwrap()
}

fn row(id: &str, age: u64, raw: usize, compressed: usize, bypass: bool) -> Value {
    json!({
        "request_id": id,
        "timestamp": format_unix_timestamp(now_unix() - age),
        "surface": "wrap",
        "format": "plain_text",
        "preset": "balanced",
        "status": "compressed",
        "original_tokens": raw,
        "compressed_tokens": compressed,
        "saved_tokens": raw - compressed,
        "savings_pct": (raw - compressed) as f64 / raw as f64 * 100.0,
        "bypass_reason": if bypass { Some("test-private-bypass") } else { None },
        "project_hash": "test-private-project",
        "projected_saved_tokens": 9999,
    })
}

#[test]
fn perf_filters_each_timing_without_exposing_rows_or_counting_missing_values() {
    let dir = Sandbox::new();
    let mut recent = row("private-recent", 30, 200, 100, false);
    recent["surface"] = json!("proxy");
    recent["transform_ms"] = json!(0.125);
    recent["total_ms"] = json!(5.5);
    let mut older = row("private-older", 86_400, 200, 100, false);
    older["surface"] = json!("proxy");
    older["upstream_ttfb_ms"] = json!(30.0);
    older["total_ms"] = json!(35.0);
    let legacy = row("private-legacy", 15, 100, 100, true);
    dir.snapshot("perf", "project", "30d", &[older, recent, legacy]);
    let run = |args: &[&str]| {
        cli()
            .arg("--config")
            .arg(dir.0.join("perf.toml"))
            .args(args)
            .output()
            .unwrap()
    };
    let report = read_json(&run(&["--json", "perf", "--since", "1h"]));
    assert_eq!(report["transform_ms"]["p50_ms"], 0.125);
    assert_eq!(report["upstream_ttfb_ms"]["samples"], 0);
    assert_eq!(report["total_ms"]["samples"], 1);
    assert_eq!(report["total_ms"]["p95_ms"], 5.5);
    assert!(!report.to_string().contains("private"));
    let default = read_json(&run(&["perf", "--json"]));
    assert_eq!(default["total_ms"]["samples"], 2);
    assert_eq!(default["upstream_ttfb_ms"]["samples"], 1);
    let text = run(&["perf", "--since", "1h"]);
    assert!(text.status.success());
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains("p50 0.125 ms"));
    assert!(text.contains("Upstream TTFB: unavailable"));
    assert!(!text.contains("private"));
    assert!(!run(&["perf", "--since", "bad"]).status.success());
}

#[test]
fn merge_separate_gain_exports_recomputes_windowed_totals_and_omits_rows() {
    let dir = Sandbox::new();
    let left = dir.snapshot(
        "a.json",
        "user",
        "30d",
        &[row("private-a", 30, 200, 100, false)],
    );
    let mut old_sdk = row("private-old-sdk", 3 * 86_400, 300, 150, false);
    old_sdk["surface"] = "sdk".into();
    let right = dir.snapshot(
        "b.json",
        "user",
        "720h",
        &[row("private-b", 31, 200, 200, true), old_sdk],
    );
    let originals = [&left, &right].map(|path| fs::read(path).unwrap());
    let output = dir.merge(
        &left,
        &right,
        &["--json", "--scope", "user", "--since", "24h"],
    );
    let summary = read_json(&output);
    assert_eq!(summary["scope"], "user");
    assert_eq!(summary["window"], "24h");
    assert_eq!(summary["requests"], 2);
    assert_eq!(summary["raw_tokens"], 400);
    assert_eq!(summary["compressed_tokens"], 300);
    assert_eq!(summary["saved_tokens"], 100);
    assert_eq!(summary["savings_pct"], 25.0);
    assert_eq!(summary["coverage_pct"], 50.0);
    assert_eq!(summary["estimated_lost_tokens"], 100);
    assert_eq!(summary["recent_requests"], json!([]));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("private-"));

    let csv = dir.merge(
        &left,
        &right,
        &["--csv", "--scope", "user", "--since", "24h"],
    );
    assert!(csv.status.success(), "{csv:?}");
    let csv = String::from_utf8(csv.stdout).unwrap();
    assert!(csv.contains("1.0,user,24h,,2,"));
    assert!(!csv.contains("private-"));
    assert_eq!(
        [&left, &right].map(|path| fs::read(path).unwrap()),
        originals
    );

    let merged = dir.write("merged.json", output.stdout);
    let output = dir.merge(
        &merged,
        &left,
        &["--json", "--scope", "user", "--since", "24h"],
    );
    assert!(!output.status.success(), "{output:?}");
}

#[test]
fn merge_fails_closed_on_overlap_even_outside_requested_window() {
    let dir = Sandbox::new();
    let repeated = row("private-duplicate-id", 2 * 86_400, 200, 100, false);
    let left = dir.snapshot(
        "first.json",
        "project",
        "30d",
        &[repeated.clone(), row("unique", 50, 40, 28, false)],
    );
    let right = dir.snapshot("overlap.json", "project", "30d", &[repeated]);
    for files in [(&left, &left), (&left, &right)] {
        let output = dir.merge(files.0, files.1, &["--json", "--since", "24h"]);
        assert!(!output.status.success(), "{output:?}");
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("duplicate request id"), "{stderr}");
        assert!(!stderr.contains("private-duplicate-id"));
    }
}

#[test]
fn merge_rejects_incompatible_and_unreconciled_snapshots_without_leaking_rows() {
    let dir = Sandbox::new();
    let left = dir.snapshot(
        "first.json",
        "project",
        "30d",
        &[row("base", 50, 108, 91, false)],
    );
    let other_scope = dir.snapshot(
        "scope.json",
        "user",
        "30d",
        &[row("other", 50, 10, 5, false)],
    );
    let other_window = dir.snapshot(
        "window.json",
        "project",
        "24h",
        &[row("other", 50, 10, 5, false)],
    );
    for right in [&other_scope, &other_window] {
        let failure = dir.merge(&left, right, &["--since", "12h"]);
        assert!(!failure.status.success(), "{failure:?}");
        assert!(failure.stdout.is_empty());
        assert!(String::from_utf8_lossy(&failure.stderr).contains("incompatible"));
    }
    let right = dir.snapshot(
        "second.json",
        "project",
        "30d",
        &[row("second", 60, 70, 51, false)],
    );
    let mut json: Value = serde_json::from_slice(&fs::read(&right).unwrap()).unwrap();
    json["raw_tokens"] = 7000.into();
    let wrong_total = dir.write("bad-total.json", json.to_string());
    let output = dir.merge(&left, &wrong_total, &["--json"]);
    assert!(!output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("does not reconcile"));
    json["raw_tokens"] = 70.into();
    json["recent_requests"][0]["timestamp"] = "test-private-invalid-timestamp".into();
    let wrong_time = dir.write("bad-time.json", json.to_string());
    let output = dir.merge(&left, &wrong_time, &["--json"]);
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("invalid row metadata"), "{stderr}");
    assert!(!stderr.contains("test-private"));
}

#[test]
fn merge_rejects_rows_ahead_of_the_rollup_clock() {
    let dir = Sandbox::new();
    let left = dir.snapshot(
        "local.json",
        "project",
        "30d",
        &[row("local", 30, 10, 5, false)],
    );
    let timestamp = format_unix_timestamp(now_unix() + 86_400);
    let mut future = row("private-future-row", 30, 10, 5, false);
    future["timestamp"] = json!(timestamp);
    // Legacy gain still includes this row; only offline merge refuses it.
    let right = dir.snapshot("future.json", "project", "30d", &[future]);
    let output = dir.merge(&left, &right, &["--json"]);
    assert!(!output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("future row timestamp"), "{stderr}");
    assert!(!stderr.contains(&timestamp));
    assert!(!stderr.contains("private-future-row"));
}

#[test]
fn merge_rejects_oversized_file_lists_and_overflowing_totals() {
    let dir = Sandbox::new();
    let left = dir.snapshot(
        "large.json",
        "project",
        "30d",
        &[row("large", 30, usize::MAX, usize::MAX, false)],
    );
    let right = dir.snapshot(
        "other.json",
        "project",
        "30d",
        &[row("other", 35, 10, 5, false)],
    );
    let output = dir.merge(&left, &right, &["--json"]);
    assert!(!output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("token total overflow"));

    let output = cli()
        .args(["gain", "--merge"])
        .args(std::iter::repeat_n(&left, 17))
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("requires 2 to 16"));
}

#[test]
fn gain_reset_requires_confirmation_and_only_clears_the_trusted_ledger() {
    let sandbox = Sandbox::new();
    let local_row = format!("{}\n", row("reset-local", 0, 100, 50, false));
    let local = sandbox.write("ledger.db", &local_row);
    let other = sandbox.write("other.db", &local_row);
    let config = sandbox.write(
        "trusted.toml",
        format!(
            "[analytics]\nenabled = true\nledger_db = {:?}\n",
            local.to_string_lossy().replace('\\', "/")
        ),
    );
    sandbox.write(
        "tokenfold.toml",
        format!(
            "[analytics]\nledger_db = {:?}\n",
            other.to_string_lossy().replace('\\', "/")
        ),
    );
    let run = |flags: &[&str]| {
        cli()
            .current_dir(&sandbox.0)
            .env("TOKENFOLD_DATA_DIR", &sandbox.0)
            .env_remove("TOKENFOLD_CONFIG")
            .env_remove("TOKENFOLD_ANALYTICS_LEDGER_DB")
            .env_remove("TOKENFOLD_ANALYTICS_ENABLED")
            .args(["--json", "gain"])
            .args(flags)
            .output()
            .unwrap()
    };

    assert_eq!(run(&["--reset"]).status.code(), Some(2));
    assert_eq!(run(&["--yes"]).status.code(), Some(2));
    assert_eq!(
        run(&["--reset", "--yes", "--since", "7d"]).status.code(),
        Some(2)
    );
    assert_eq!(fs::read(&local).unwrap(), local_row.as_bytes());
    let flags = ["--config", config.to_str().unwrap(), "--reset", "--yes"];
    assert_eq!(
        read_json(&run(&flags)),
        json!({"reset": true, "removed_records": 1})
    );
    assert_eq!(fs::read(&local).unwrap(), b"");
    assert_eq!(read_json(&run(&flags))["removed_records"], 0);
    assert_eq!(fs::read(&other).unwrap(), local_row.as_bytes());

    fs::write(&local, "not a ledger\n").unwrap();
    let rejected = run(&flags);
    assert!(!rejected.status.success(), "{rejected:?}");
    assert_eq!(fs::read(&local).unwrap(), b"not a ledger\n");
}

#[test]
fn gain_reset_refuses_a_project_selected_ledger_and_does_not_create_a_missing_ledger() {
    let sandbox = Sandbox::new();
    let project = sandbox.write("worktree-owned.db", "project-owned data\n");
    sandbox.write(
        "tokenfold.toml",
        format!(
            "[analytics]\nledger_db = {:?}\n",
            project.to_string_lossy().replace('\\', "/")
        ),
    );
    let command = || {
        cli()
            .current_dir(&sandbox.0)
            .env("TOKENFOLD_DATA_DIR", sandbox.0.join("unused-data"))
            .env_remove("TOKENFOLD_CONFIG")
            .env_remove("TOKENFOLD_ANALYTICS_LEDGER_DB")
            .env_remove("TOKENFOLD_ANALYTICS_ENABLED")
            .args(["--json", "gain", "--reset", "--yes"])
            .output()
            .unwrap()
    };
    let refused = command();
    assert_eq!(refused.status.code(), Some(5));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("project-selected ledger"));
    assert!(!sandbox.0.join("unused-data").exists());
    fs::remove_file(sandbox.0.join("tokenfold.toml")).unwrap();
    let result = command();
    assert_eq!(read_json(&result)["removed_records"], 0);
    assert!(!sandbox.0.join("unused-data").exists());
    assert_eq!(fs::read(&project).unwrap(), b"project-owned data\n");
}

#[test]
fn static_gain_reports_only_numeric_aggregates() {
    let dir = Sandbox::new();
    let left = dir.snapshot(
        "a",
        "project",
        "30d",
        &[row("private-a", 30, 200, 100, false)],
    );
    let right = dir.snapshot(
        "b",
        "project",
        "30d",
        &[row("private-b", 31, 200, 150, false)],
    );
    for flag in ["--html", "--markdown"] {
        let local = cli()
            .arg("--config")
            .arg(dir.0.join("a.toml"))
            .args(["gain", flag, "--scope", "<script>private</script>"])
            .output()
            .unwrap();
        for (output, saved) in [(local, 100), (dir.merge(&left, &right, &[flag]), 150)] {
            assert!(output.status.success(), "{output:?}");
            let report = String::from_utf8(output.stdout).unwrap();
            assert!(!report.contains("private") && !report.contains("9999"));
            if flag == "--html" {
                assert!(report.starts_with("<!doctype html>"));
                assert!(report.contains(&format!("Saved tokens</th><td>{saved}</td>")));
            } else {
                assert!(report.starts_with("# Tokenfold savings"));
                assert!(report.contains(&format!("| Saved tokens | {saved} |")));
            }
        }
    }
}

#[test]
fn static_formats_cannot_mix_or_reset_the_ledger() {
    let dir = Sandbox::new();
    dir.snapshot(
        "a",
        "project",
        "30d",
        &[row("private", 30, 200, 100, false)],
    );
    let ledger = dir.0.join("a.db");
    let before = fs::read(&ledger).unwrap();
    for flag in ["--html", "--markdown"] {
        let other = if flag == "--html" {
            "--markdown"
        } else {
            "--html"
        };
        for args in [
            vec!["gain", flag, other],
            vec!["gain", flag, "--csv"],
            vec!["gain", flag, "--json"],
            vec!["--json", "gain", flag],
            vec!["gain", flag, "--reset", "--yes"],
        ] {
            let output = cli()
                .arg("--config")
                .arg(dir.0.join("a.toml"))
                .args(&args)
                .output()
                .unwrap();
            assert!(!output.status.success(), "{args:?}");
        }
    }
    assert_eq!(fs::read(ledger).unwrap(), before);
}

#[test]
fn daily_gain_csv_uses_the_selected_window_without_private_rows() {
    let dir = Sandbox::new();
    let recent = row("private", 60, 200, 120, false);
    let date = &recent["timestamp"].as_str().unwrap()[..10];
    dir.snapshot(
        "days",
        "project",
        "30d",
        &[recent.clone(), row("old", 172800, 300, 100, false)],
    );
    let run = |args: &[&str]| {
        cli()
            .arg("--config")
            .arg(dir.0.join("days.toml"))
            .args(args)
            .output()
            .unwrap()
    };
    for args in [
        &["gain", "--series", "daily"][..],
        &["gain", "--csv", "--series", "weekly"],
        &["gain", "--csv", "--series", "daily", "--json"],
        &["--json", "gain", "--csv", "--series", "daily"],
        &[
            "gain", "--csv", "--series", "daily", "--merge", "days", "days",
        ],
        &["gain", "--days", "0"],
        &["gain", "--days", "1", "--since", "1d"],
        &["gain", "--days", "1", "--reset", "--yes"],
        &["gain", "--csv", "--series", "daily", "--reset", "--yes"],
    ] {
        assert!(!run(args).status.success(), "{args:?}");
    }
    let result = run(&["gain", "--days", "1", "--series", "daily", "--csv"]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        format!("date,requests,raw_tokens,compressed_tokens,saved_tokens\n{date},1,200,120,80\n")
    );
    let gain = read_json(&run(&["gain", "--days", "1", "--json"]));
    assert_eq!(gain["window"], "1d");
    assert_eq!(gain["requests"], 1);
}

#[test]
fn gain_groups_are_private_and_today_starts_at_utc_midnight() {
    let dir = Sandbox::new();
    let mut record = row("private-id", 86_400, 200, 120, false);
    record["model"] = json!("gpt-4o");
    dir.snapshot("groups", "project", "30d", &[record]);
    let run = |args: &[&str]| {
        cli()
            .arg("--config")
            .arg(dir.0.join("groups.toml"))
            .args(args)
            .output()
            .unwrap()
    };
    for args in [
        &["gain", "--by-client", "--by-model"][..],
        &["gain", "--by-provider", "--by-project"],
        &["gain", "--by-project", "--by-model"],
        &["gain", "--by-tag", "--csv"],
        &["gain", "--by-session", "--scope", "project"],
        &["gain", "--by-agent", "--reset", "--yes"],
        &["gain", "--by-model", "--reset", "--yes"],
        &["gain", "--by-client", "--csv"],
        &["gain", "--by-model", "--scope", "project"],
        &["gain", "--today", "--days", "1"],
        &["gain", "--today", "--since", "1h"],
        &["gain", "--today", "--reset", "--yes"],
    ] {
        assert!(!run(args).status.success(), "{args:?}");
    }
    for (flag, label) in [("--by-client", "wrap"), ("--by-model", "gpt-4o")] {
        let groups = read_json(&run(&["--json", "gain", flag]));
        assert_eq!(
            groups,
            json!([{"label": label, "requests":1, "raw_tokens":200, "compressed_tokens":120, "saved_tokens":80}])
        );
        assert_eq!(
            read_json(&run(&["gain", flag, "--today", "--json"])),
            json!([])
        );
        let output = run(&["gain", flag]);
        assert!(output.status.success());
        let report = String::from_utf8(output.stdout).unwrap();
        assert!(report.contains(label) && report.contains("saved 80"));
        assert!(!report.contains("private"));
    }
    let today = read_json(&run(&["gain", "--today", "--json"]));
    assert_eq!(today["requests"], 0);
    assert!(
        today["window"]
            .as_str()
            .unwrap()
            .strip_suffix('s')
            .unwrap()
            .parse::<u64>()
            .unwrap()
            < 86_400
    );
}

#[test]
fn gain_attribution_groups_revalidate_labels_and_count_legacy_rows() {
    let dir = Sandbox::new();
    let fields = [
        ("--by-provider", "provider_label", "gemini"),
        ("--by-project", "project_hash", "0123456789abcdef"),
        ("--by-tag", "tag", "1111111111111111"),
        ("--by-agent", "agent_label", "2222222222222222"),
        ("--by-session", "session_id", "3333333333333333"),
    ];
    let mut valid = row("private-valid", 60, 200, 120, false);
    let mut invalid = row("private-invalid", 60, 100, 50, false);
    for (_, key, label) in fields {
        valid[key] = json!(label);
        invalid[key] = json!("private-untrusted");
    }
    let mut legacy = row("private-legacy", 60, 100, 100, true);
    legacy.as_object_mut().unwrap().remove("project_hash");
    dir.snapshot("labels", "project", "30d", &[valid, invalid, legacy]);
    for (flag, _, label) in fields {
        let run = || {
            let mut cmd = cli();
            cmd.arg("--config")
                .arg(dir.0.join("labels.toml"))
                .args(["gain", flag]);
            cmd
        };
        let groups = read_json(&run().arg("--json").output().unwrap());
        assert_eq!(
            groups,
            json!([
                {"label": label, "requests":1, "raw_tokens":200, "compressed_tokens":120, "saved_tokens":80},
                {"label": "unknown", "requests":2, "raw_tokens":200, "compressed_tokens":150, "saved_tokens":50}
            ]),
            "{flag}"
        );
        let output = run().output().unwrap();
        assert!(output.status.success());
        let report = String::from_utf8(output.stdout).unwrap();
        assert!(report.contains(label) && report.contains("unknown"));
        assert!(!report.contains("private"));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("private"));
    }
}
