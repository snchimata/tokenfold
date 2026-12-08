//! Integration tests for `wrap --rtk` composition.
//!
//! RTK is faked with a tiny script the test writes and points `TOKENFOLD_RTK_BIN` at, driven by
//! env vars (`FAKE_RTK_VERSION`, `FAKE_RTK_STDOUT`, `FAKE_RTK_EXIT`, `FAKE_RTK_TEE`) that the
//! test sets on the tokenfold child and tokenfold passes through to RTK. Covers the ENGINEERING
//! v0.3 RTK gate list: missing/incompatible preflight fail-open, staged receipts, double-filter
//! avoidance, nonzero-child propagation, and CCR complete/secret/absent capture.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::Value;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tokenfold")
}

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn unique_dir(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("tf_rtk_{tag}_{}_{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

const FAKE_RTK_SH: &str = r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "${FAKE_RTK_VERSION:-rtk 0.4.1}"
  exit 0
fi
if [ "$1" = "config" ] && [ "$2" = "recall" ]; then
  if [ "$FAKE_RTK_MODE" = failed ]; then printf 'recall mode: tee\n'; exit 3; fi
  if [ "$FAKE_RTK_MODE" = ambiguous ]; then printf 'recall mode: tee\nrecall mode: sqlite\n'; exit 0; fi
  if [ -n "$FAKE_RTK_MODE" ]; then printf 'recall mode: %s\n' "$FAKE_RTK_MODE"; else printf 'recall mode: tee\n'; fi
  exit 0
fi
if [ "$FAKE_RTK_EXPECT_DB_BLOCK" = 1 ] && [ ! -d "$RTK_RECALL_DB" ]; then exit 98; fi
if [ -n "$FAKE_RTK_ARCHIVE" ]; then
  if [ "$FAKE_RTK_LEGACY" = 1 ]; then archive="$RTK_TEE"; else archive="$RTK_RECALL"; fi
  if [ "$archive" != 0 ]; then printf '%s' 'unredacted test archive' > "$FAKE_RTK_ARCHIVE"; fi
fi
if [ -n "$RTK_TEE_DIR" ] && [ -n "$FAKE_RTK_TEE" ]; then
  printf '%s' "$FAKE_RTK_TEE" > "$RTK_TEE_DIR/raw.log"
  if [ -n "$FAKE_RTK_TEE_TRUNCATED_AT" ]; then
    printf '\n\n--- truncated at %s bytes ---' "$FAKE_RTK_TEE_TRUNCATED_AT" >> "$RTK_TEE_DIR/raw.log"
  fi
fi
printf '%s' "${FAKE_RTK_STDOUT:-FILTERED}"
exit "${FAKE_RTK_EXIT:-0}"
"#;

const FAKE_RTK_CMD: &str = "@echo off\r\n\
if \"%~1\"==\"--version\" (\r\n\
  if defined FAKE_RTK_VERSION (echo %FAKE_RTK_VERSION%) else (echo rtk 0.4.1)\r\n\
  exit /b 0\r\n\
)\r\n\
if \"%~1 %~2\"==\"config recall\" goto recall_mode\r\n\
if \"%FAKE_RTK_EXPECT_DB_BLOCK%\"==\"1\" if not exist \"%RTK_RECALL_DB%\\.\" exit /b 98\r\n\
if defined FAKE_RTK_ARCHIVE (\r\n\
  if \"%FAKE_RTK_LEGACY%\"==\"1\" (\r\n\
    if not \"%RTK_TEE%\"==\"0\" >\"%FAKE_RTK_ARCHIVE%\" echo unredacted test archive\r\n\
  ) else (\r\n\
    if not \"%RTK_RECALL%\"==\"0\" >\"%FAKE_RTK_ARCHIVE%\" echo unredacted test archive\r\n\
  )\r\n\
)\r\n\
if defined RTK_TEE_DIR if defined FAKE_RTK_TEE >\"%RTK_TEE_DIR%\\raw.log\" echo %FAKE_RTK_TEE%\r\n\
if defined RTK_TEE_DIR if defined FAKE_RTK_TEE_TRUNCATED_AT (\r\n\
  >>\"%RTK_TEE_DIR%\\raw.log\" echo(\r\n\
  >>\"%RTK_TEE_DIR%\\raw.log\" echo --- truncated at %FAKE_RTK_TEE_TRUNCATED_AT% bytes ---\r\n\
)\r\n\
if defined FAKE_RTK_STDOUT (echo %FAKE_RTK_STDOUT%) else (echo FILTERED)\r\n\
if defined FAKE_RTK_EXIT exit /b %FAKE_RTK_EXIT%\r\n\
exit /b 0\r\n\
:recall_mode\r\n\
if \"%FAKE_RTK_MODE%\"==\"failed\" (\r\n\
  echo recall mode: tee\r\n\
  exit /b 3\r\n\
)\r\n\
if \"%FAKE_RTK_MODE%\"==\"ambiguous\" (\r\n\
  echo recall mode: tee\r\n\
  echo recall mode: sqlite\r\n\
  exit /b 0\r\n\
)\r\n\
if defined FAKE_RTK_MODE (echo recall mode: %FAKE_RTK_MODE%) else (echo recall mode: tee)\r\n\
exit /b 0\r\n";

/// Writes a platform-appropriate fake `rtk` into `dir` and returns its path.
fn fake_rtk(dir: &Path) -> PathBuf {
    if cfg!(windows) {
        let p = dir.join("rtk.cmd");
        std::fs::write(&p, FAKE_RTK_CMD).unwrap();
        p
    } else {
        let p = dir.join("rtk");
        std::fs::write(&p, FAKE_RTK_SH).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        p
    }
}

/// A tokenfold command with an isolated data home, so the ledger/retrieval store never touch the
/// developer's real home directory.
fn tf(dir: &Path) -> Command {
    let mut c = Command::new(bin());
    c.env("XDG_DATA_HOME", dir.join("xdg"))
        .env("HOME", dir.join("home"))
        .env("TOKENFOLD_POLICY_DEADLINE_MS", "5000");
    c
}

fn report_from_stderr(stderr: &[u8]) -> Value {
    serde_json::from_slice(stderr)
        .unwrap_or_else(|e| panic!("stderr not JSON ({e}): {}", String::from_utf8_lossy(stderr)))
}

/// Recursively collects `*.bin` files under `root` (the retrieval store layout).
fn stored_bins(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(root) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(stored_bins(&p));
            } else if p.extension().is_some_and(|x| x == "bin") {
                out.push(p);
            }
        }
    }
    out
}

#[test]
fn rtk_missing_falls_open_to_tokenfold_only() {
    let dir = unique_dir("missing");
    let out = tf(&dir)
        .env("TOKENFOLD_RTK_BIN", dir.join("does-not-exist"))
        .args(["wrap", "--rtk", "--json", "--", "git", "--version"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = report_from_stderr(&out.stderr);
    let stages = report["pipeline"]["stages"].as_array().unwrap();
    assert_eq!(stages[0]["id"], "rtk");
    assert_eq!(stages[0]["status"], "unavailable");
    assert_eq!(stages[1]["id"], "tokenfold");
    // The child still ran (tokenfold-only path), so a payload was produced.
    assert!(!out.stdout.is_empty());
}

#[test]
fn rtk_incompatible_version_falls_open() {
    let dir = unique_dir("incompat");
    let rtk = fake_rtk(&dir);
    let out = tf(&dir)
        .env("TOKENFOLD_RTK_BIN", &rtk)
        .env("FAKE_RTK_VERSION", "garbage-no-version")
        .args(["wrap", "--rtk", "--json", "--", "git", "--version"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let report = report_from_stderr(&out.stderr);
    assert_eq!(report["pipeline"]["stages"][0]["status"], "incompatible");
}

#[test]
fn rtk_runs_and_composes_staged_receipt() {
    let dir = unique_dir("compose");
    let rtk = fake_rtk(&dir);
    let out = tf(&dir)
        .env("TOKENFOLD_RTK_BIN", &rtk)
        .args(["wrap", "--rtk", "--json", "--", "git", "--version"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = report_from_stderr(&out.stderr);
    let stages = report["pipeline"]["stages"].as_array().unwrap();
    assert_eq!(stages[0]["id"], "rtk");
    assert_eq!(stages[0]["status"], "applied");
    assert_eq!(stages[0]["provenance"], "external:rtk@0.4.1");
    assert_eq!(
        stages[0]["bypass_reason"],
        "pre-RTK output was not captured; external rewrite not verified"
    );
    assert!(report["pipeline"]["raw_input_tokens"].is_null());
    assert!(report["pipeline"]["total_saved_tokens"].is_null());
    assert_eq!(stages[1]["id"], "tokenfold");
    // tokenfold compressed RTK's filtered output, never git's real output.
    let payload = String::from_utf8_lossy(&out.stdout);
    assert!(payload.contains("FILTERED"), "payload: {payload}");
    assert!(
        !payload.contains("git version"),
        "tokenfold must see RTK output, not raw git: {payload}"
    );
}

#[test]
fn rtk_run_skips_overlapping_tokenfold_filter() {
    let dir = unique_dir("nofilter");
    let rtk = fake_rtk(&dir);
    // `git diff` matches a built-in tokenfold filter pack; --rtk must skip it (no double filter).
    let out = tf(&dir)
        .env("TOKENFOLD_RTK_BIN", &rtk)
        .args(["wrap", "--rtk", "--json", "--", "git", "diff"])
        .output()
        .unwrap();
    let report = report_from_stderr(&out.stderr);
    assert!(
        report["command"]["filter_pack_id"].is_null(),
        "tokenfold filter must be skipped when RTK ran: {}",
        report["command"]
    );
}

#[test]
fn rtk_nonzero_child_exit_is_propagated_and_output_preserved() {
    let dir = unique_dir("exit");
    let rtk = fake_rtk(&dir);
    let out = tf(&dir)
        .env("TOKENFOLD_RTK_BIN", &rtk)
        .env("FAKE_RTK_EXIT", "3")
        .args(["wrap", "--rtk", "--", "git", "--version"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert!(!out.stdout.is_empty());
}

#[test]
fn rtk_does_not_archive_without_raw_capture_consent() {
    let dir = unique_dir("rtk_archive_consent");
    let rtk = fake_rtk(&dir);
    let mut implicit_archives = Vec::new();
    for legacy in ["0", "1"] {
        let archive = dir.join(format!("archive-{legacy}"));
        let out = tf(&dir)
            .env("TOKENFOLD_RTK_BIN", &rtk)
            .env("FAKE_RTK_LEGACY", legacy)
            .env("FAKE_RTK_ARCHIVE", &archive)
            .env("FAKE_RTK_EXIT", "17")
            .env("RTK_RECALL", "1")
            .env("RTK_TEE", "1")
            .args(["wrap", "--rtk", "--json", "--", "git", "--version"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(17));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "FILTERED");
        let report = report_from_stderr(&out.stderr);
        assert_eq!(report["pipeline"]["raw_capture"], "not_applicable");
        if archive.exists() {
            implicit_archives.push(legacy);
        }
    }
    assert!(
        implicit_archives.is_empty(),
        "implicit RTK archives: {implicit_archives:?}"
    );
}

#[test]
fn rtk_capture_cannot_enable_unverified_archive_modes() {
    let dir = unique_dir("rtk_capture_mode");
    let rtk = fake_rtk(&dir);
    for mode in ["sqlite", "disabled", "unknown", "failed", "ambiguous"] {
        let archive = dir.join(format!("archive-{mode}"));
        let store = dir.join(format!("store-{mode}"));
        let out = tf(&dir)
            .env("TOKENFOLD_RTK_BIN", &rtk)
            .env("TOKENFOLD_RETRIEVAL_STORE_PATH", &store)
            .env("FAKE_RTK_MODE", mode)
            .env("FAKE_RTK_ARCHIVE", &archive)
            .env(
                "FAKE_RTK_TEE",
                "synthetic full output longer than the filtered result",
            )
            .env("FAKE_RTK_EXIT", "17")
            .env("RTK_RECALL", "1")
            .env("RTK_TEE", "1")
            .args([
                "wrap",
                "--rtk",
                "--rtk-capture-raw",
                "--json",
                "--",
                "git",
                "--version",
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(17), "mode {mode}");
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "FILTERED");
        let report = report_from_stderr(&out.stderr);
        assert!(!archive.exists(), "implicit archive in mode {mode}");
        assert_eq!(
            report["pipeline"]["raw_capture"], "unavailable",
            "mode {mode}"
        );
        assert!(report["pipeline"]["raw_input_bytes"].is_null());
        assert!(stored_bins(&store).is_empty());
    }
}

#[test]
fn ccr_complete_capture_persists_and_reports_full() {
    let dir = unique_dir("ccr_ok");
    let rtk = fake_rtk(&dir);
    let store = dir.join("store");
    let out = tf(&dir)
        .env("TOKENFOLD_RTK_BIN", &rtk)
        .env("FAKE_RTK_EXPECT_DB_BLOCK", "1")
        .env(
            "FAKE_RTK_TEE",
            "the complete pre-RTK raw output, longer than the filtered stdout",
        )
        .env("TOKENFOLD_RETRIEVAL_STORE_PATH", &store)
        .args([
            "wrap",
            "--rtk",
            "--rtk-capture-raw",
            "--json",
            "--",
            "git",
            "--version",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = report_from_stderr(&out.stderr);
    let pipeline = &report["pipeline"];
    assert_eq!(pipeline["raw_capture"], "complete");
    assert_eq!(pipeline["upstream_recoverability"], "full");
    assert_eq!(pipeline["stages"][0]["recoverability"], "full");
    assert!(!pipeline["stages"][0]["evidence_ref"].is_null());
    assert!(pipeline["raw_input_bytes"].as_u64().unwrap() > 0);
    assert!(
        !stored_bins(&store).is_empty(),
        "expected a stored raw capture under {store:?}"
    );
}

#[test]
fn wrap_no_growth_rejects_a_shorter_rtk_candidate_with_higher_bpe_cost() {
    let dir = unique_dir("ccr_token_growth");
    let rtk = fake_rtk(&dir);
    let store = dir.join("store");
    let raw = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let filtered = "a1b2c3d4e5f6g7h8i9j0";
    let estimator = tokenfold_core::pipeline::configured_estimator();
    assert!(filtered.len() < raw.len());
    assert!(estimator.count_bytes(filtered.as_bytes()) > estimator.count_bytes(raw.as_bytes()));
    let out = tf(&dir)
        .env("TOKENFOLD_RTK_BIN", &rtk)
        .env("FAKE_RTK_TEE", raw)
        .env("FAKE_RTK_STDOUT", filtered)
        .env("FAKE_RTK_EXIT", "3")
        .env("TOKENFOLD_RETRIEVAL_STORE_PATH", &store)
        .args([
            "wrap",
            "--rtk",
            "--rtk-capture-raw",
            "--json",
            "--",
            "git",
            "--version",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let captured = if cfg!(windows) {
        format!("{raw}\r\n")
    } else {
        raw.to_string()
    };
    assert_eq!(out.stdout, captured.as_bytes());
    let report = report_from_stderr(&out.stderr);
    assert_eq!(report["command"]["never_worse_applied"], true);
    let pipe = &report["pipeline"];
    assert_eq!(pipe["raw_capture"], "complete");
    assert_eq!(pipe["stages"][0]["status"], "rolled_back");
    assert_eq!(
        pipe["raw_input_tokens"],
        estimator.count_bytes(captured.as_bytes())
    );
    assert_eq!(pipe["raw_input_tokens"], pipe["final_output_tokens"]);
    assert_eq!(pipe["total_saved_tokens"], 0);
    assert!(pipe["stages"][0]["evidence_ref"].is_null());
    assert!(stored_bins(&store).is_empty());
}

#[test]
fn wrap_no_growth_keeps_valid_raw_json_when_the_rtk_candidate_is_truncated() {
    let dir = unique_dir("ccr_invalid_candidate");
    let rtk = fake_rtk(&dir);
    let store = dir.join("store");
    let raw = r#"{"result":"the original JSON must remain valid"}"#;
    let out = tf(&dir)
        .env("TOKENFOLD_RTK_BIN", &rtk)
        .env("FAKE_RTK_TEE", raw)
        .env("FAKE_RTK_STDOUT", r#"{"result":"#)
        .env("TOKENFOLD_RETRIEVAL_STORE_PATH", &store)
        .args([
            "wrap",
            "--rtk",
            "--rtk-capture-raw",
            "--json",
            "--",
            "git",
            "--version",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let actual = serde_json::from_slice::<Value>(&out.stdout);
    assert_eq!(actual.unwrap(), serde_json::from_str::<Value>(raw).unwrap());
    let report = report_from_stderr(&out.stderr);
    assert!(report["bypass"].is_null());
    assert!(report["command"]["bypass_reason"].is_null());
    assert_eq!(report["pipeline"]["stages"][0]["status"], "rolled_back");
    assert!(stored_bins(&store).is_empty());
}

#[test]
fn rtk_uses_the_model_encoding_to_count_both_stages() {
    use tokenfold_core::token_estimator::{TiktokenEstimator, TokenEstimator};
    let dir = unique_dir("ccr_model_accounting");
    let rtk = fake_rtk(&dir);
    std::fs::write(
        dir.join("models.toml"),
        r#"
[models."local-chat"]
provider = "openai"
tokenizer = "cl100k_base"
is_exact = true
context_tokens = 10000
max_output_tokens = 1000
"#,
    )
    .unwrap();
    let raw = r#"{"model":"local-chat","messages":[{"role":"system","content":"These words stay protected even when a target is too small for them."}]}"#;
    let filtered = r#"{"model":"local-chat","messages":[{"role":"user","content":"hello"}]}"#;
    let out = tf(&dir)
        .env("TOKENFOLD_RTK_BIN", &rtk)
        .env("TOKENFOLD_CONFIG_DIR", &dir)
        .env("FAKE_RTK_TEE", raw)
        .env("FAKE_RTK_STDOUT", filtered)
        .args([
            "wrap",
            "--rtk",
            "--rtk-capture-raw",
            "--json",
            "--",
            "git",
            "--version",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = report_from_stderr(&out.stderr);
    assert_eq!(report["estimator"]["model"], "cl100k_base");
    let captured = if cfg!(windows) {
        format!("{raw}\r\n")
    } else {
        raw.to_string()
    };
    let expected = TiktokenEstimator::cl100k_base()
        .unwrap()
        .count_bytes(captured.as_bytes());
    assert_ne!(
        expected,
        tokenfold_core::pipeline::configured_estimator().count_bytes(captured.as_bytes())
    );
    assert_eq!(report["pipeline"]["raw_input_tokens"], expected);
    assert_eq!(
        report["pipeline"]["stages"][0]["output_tokens"],
        report["original_tokens"]
    );
}

#[test]
fn ccr_deadline_does_not_persist_the_complete_raw_capture() {
    let dir = unique_dir("ccr_deadline");
    let rtk = fake_rtk(&dir);
    let store = dir.join("store");
    let out = tf(&dir)
        .env("TOKENFOLD_RTK_BIN", &rtk)
        .env("TOKENFOLD_POLICY_DEADLINE_MS", "0")
        .env("TOKENFOLD_RETRIEVAL_STORE_PATH", &store)
        .env(
            "FAKE_RTK_TEE",
            "complete pre-RTK output longer than the filtered result",
        )
        .args([
            "wrap",
            "--rtk",
            "--rtk-capture-raw",
            "--json",
            "--",
            "git",
            "--version",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let report = report_from_stderr(&out.stderr);
    assert_eq!(report["bypass"]["reason"], "deadline");
    assert_eq!(report["pipeline"]["raw_capture"], "complete");
    assert!(report["pipeline"]["stages"][0]["evidence_ref"].is_null());
    assert!(stored_bins(&store).is_empty());
}

#[test]
fn ccr_secret_capture_is_never_persisted() {
    let dir = unique_dir("ccr_secret");
    let rtk = fake_rtk(&dir);
    let store = dir.join("store");
    let out = tf(&dir)
        .env("TOKENFOLD_RTK_BIN", &rtk)
        // AWS-access-key-shaped secret, longer than the filtered stdout so capture is "complete".
        .env(
            "FAKE_RTK_TEE",
            "AKIAIOSFODNN7EXAMPLE plus more raw output text",
        )
        .env("TOKENFOLD_RETRIEVAL_STORE_PATH", &store)
        .args([
            "wrap",
            "--rtk",
            "--rtk-capture-raw",
            "--json",
            "--",
            "git",
            "--version",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let report = report_from_stderr(&out.stderr);
    let pipeline = &report["pipeline"];
    // Capture was complete, but persistence was refused -> unrecoverable.
    assert_eq!(pipeline["upstream_recoverability"], "none");
    assert_eq!(pipeline["stages"][0]["recoverability"], "none");
    let reason = pipeline["stages"][0]["bypass_reason"]
        .as_str()
        .unwrap_or_default();
    assert!(reason.contains("secret"), "bypass_reason: {reason}");
    assert!(
        stored_bins(&store).is_empty(),
        "secret-matched bytes must never be persisted"
    );
}

#[test]
fn ccr_malformed_capture_replaces_the_filtered_result_without_persisting() {
    let dir = unique_dir("ccr_invalid_json");
    let rtk = fake_rtk(&dir);
    let store = dir.join("store");
    let raw = r#"{"messages":[{"role":"tool","content":"incomplete"#;
    let out = tf(&dir)
        .env("TOKENFOLD_RTK_BIN", &rtk)
        .env("FAKE_RTK_TEE", raw)
        .env("TOKENFOLD_RETRIEVAL_STORE_PATH", &store)
        .args([
            "wrap",
            "--rtk",
            "--rtk-capture-raw",
            "--json",
            "--",
            "git",
            "--version",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", out.stderr);
    let expected = if cfg!(windows) {
        format!("{raw}\r\n")
    } else {
        raw.to_owned()
    };
    assert_eq!(out.stdout, expected.as_bytes());
    let report = report_from_stderr(&out.stderr);
    let pipeline = &report["pipeline"];
    assert_eq!(report["bypass"]["reason"], "invalid_json");
    assert_eq!(report["command"]["raw_output_bytes"], expected.len());
    assert_eq!(report["command"]["stdout_bytes"], expected.len());
    assert_eq!(report["command"]["stderr_bytes"], 0);
    assert_eq!(pipeline["raw_capture"], "complete");
    assert_eq!(pipeline["stages"][0]["status"], "rolled_back");
    assert!(pipeline["stages"][0]["evidence_ref"].is_null());
    assert!(stored_bins(&store).is_empty());
}

#[test]
fn ccr_protected_workflow_capture_replaces_the_filtered_result_without_persisting() {
    let dir = unique_dir("ccr_workflow");
    let rtk = fake_rtk(&dir);
    let store = dir.join("store");
    let raw =
        r#"{ "report" : "\u003cworkflow-build\u003eKeep  all  bytes\u003c/workflow-build\u003e" }"#;
    let out = tf(&dir)
        .env("TOKENFOLD_RTK_BIN", &rtk)
        .env("FAKE_RTK_TEE", raw)
        .env("TOKENFOLD_RETRIEVAL_STORE_PATH", &store)
        .args([
            "wrap",
            "--rtk",
            "--rtk-capture-raw",
            "--json",
            "--",
            "git",
            "--version",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", out.stderr);
    let expected = if cfg!(windows) {
        format!("{raw}\r\n")
    } else {
        raw.to_owned()
    };
    assert_eq!(out.stdout, expected.as_bytes());
    let report = report_from_stderr(&out.stderr);
    assert_eq!(report["bypass"]["reason"], "workflow_tag");
    assert_eq!(report["pipeline"]["raw_capture"], "complete");
    assert_eq!(report["pipeline"]["stages"][0]["status"], "rolled_back");
    assert!(report["pipeline"]["stages"][0]["evidence_ref"].is_null());
    assert!(stored_bins(&store).is_empty());
}

#[test]
fn ccr_absent_capture_reports_unrecoverable() {
    let dir = unique_dir("ccr_absent");
    let rtk = fake_rtk(&dir); // FAKE_RTK_TEE unset -> RTK writes no tee file.
    let out = tf(&dir)
        .env("TOKENFOLD_RTK_BIN", &rtk)
        .args([
            "wrap",
            "--rtk",
            "--rtk-capture-raw",
            "--json",
            "--",
            "git",
            "--version",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let pipeline = report_from_stderr(&out.stderr)["pipeline"].clone();
    assert_eq!(pipeline["raw_capture"], "unavailable");
    assert_eq!(pipeline["upstream_recoverability"], "none");
    assert!(pipeline["raw_input_bytes"].is_null());
}

#[test]
fn ccr_inline_truncation_footer_never_becomes_an_original() {
    let dir = unique_dir("ccr_inline_truncation");
    let rtk = fake_rtk(&dir);
    let store = dir.join("store");
    let filtered = "filtered result";
    let out = tf(&dir)
        .env("TOKENFOLD_RTK_BIN", &rtk)
        .env(
            "FAKE_RTK_TEE",
            "only a prefix of the original captured command output",
        )
        .env("FAKE_RTK_TEE_TRUNCATED_AT", "51")
        .env("FAKE_RTK_STDOUT", filtered)
        .env("FAKE_RTK_EXIT", "3")
        .env("TOKENFOLD_RETRIEVAL_STORE_PATH", &store)
        .args([
            "wrap",
            "--rtk",
            "--rtk-capture-raw",
            "--json",
            "--",
            "git",
            "--version",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), filtered);
    let report = report_from_stderr(&out.stderr);
    let pipeline = &report["pipeline"];
    assert_eq!(pipeline["raw_capture"], "partial");
    assert_eq!(pipeline["upstream_recoverability"], "none");
    assert!(pipeline["raw_input_bytes"].is_null());
    assert!(pipeline["raw_input_tokens"].is_null());
    assert!(pipeline["total_saved_tokens"].is_null());
    assert!(pipeline["stages"][0]["evidence_ref"].is_null());
    assert!(stored_bins(&store).is_empty());
}

#[test]
fn doctor_reports_rtk_missing_without_failing() {
    let dir = unique_dir("doc_missing");
    let out = tf(&dir)
        .env("TOKENFOLD_RTK_BIN", dir.join("nope"))
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["rtk"]["status"], "missing");
    assert_eq!(report["rtk"]["compatible"], false);
}

#[test]
fn doctor_reports_rtk_available_with_capture_guidance() {
    let dir = unique_dir("doc_avail");
    let rtk = fake_rtk(&dir);
    let out = tf(&dir)
        .env("TOKENFOLD_RTK_BIN", &rtk)
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["rtk"]["status"], "available");
    assert_eq!(report["rtk"]["compatible"], true);
    assert_eq!(report["rtk"]["version"], "0.4.1");
    // Tee is off by default; capture is not ready until the user enables RTK's [tee] section.
    assert_eq!(report["rtk"]["raw_capture"], "unavailable");
}

/// Regression: on the `--rtk` fail-open path the command-specific filter pack still runs, so the
/// tokenfold pipeline stage must measure bytes over the *post-filter* compress input (not the raw
/// command output). Otherwise the filter's byte reduction is wrongly credited to tokenfold_core
/// and the stage's saved_bytes disagrees with its saved_tokens.
#[test]
fn failopen_filter_reduction_is_not_credited_to_tokenfold_stage() {
    let dir = unique_dir("failopen_filter");
    let project = dir.join("proj.toml");
    let trust = dir.join("trust.json");
    let config = dir.join("cfg.toml");
    // A trusted project filter matching `git --version` that replaces "git version" (11 bytes)
    // with "git" (3 bytes), which reduces the byte and local token counts.
    std::fs::write(
        &project,
        "schema_version = \"1.0\"\n\n[pack]\nid = \"failopen-pack\"\nversion = \"1.0.0\"\n\n\
         [[filters]]\nid = \"gv\"\nversion = \"1.0.0\"\nmatch_command = [\"git\", \"--version\"]\n\n\
         [[filters.stages]]\ntype = \"replace\"\npattern = \"git version\"\nreplacement = \"git\"\n",
    )
    .unwrap();
    std::fs::write(
        &config,
        format!(
            "[filters]\nproject_filters = {:?}\ntrust_store = {:?}\n",
            project.to_string_lossy().replace('\\', "/"),
            trust.to_string_lossy().replace('\\', "/"),
        ),
    )
    .unwrap();

    let out = tf(&dir)
        .args(["filters", "trust", "--config"])
        .arg(&config)
        .arg(&project)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "trust failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // rtk missing -> fail open; the git-version filter still runs on the raw command output.
    let out = tf(&dir)
        .env("TOKENFOLD_RTK_BIN", dir.join("no-such-rtk"))
        .args(["--json", "wrap", "--rtk", "--config"])
        .arg(&config)
        .args(["--", "git", "--version"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = report_from_stderr(&out.stderr);
    // Fail-open still filtered (double-filter avoidance only applies when RTK actually ran).
    assert_eq!(report["command"]["filter_pack_id"], "failopen-pack");
    let raw_bytes = report["command"]["raw_output_bytes"].as_u64().unwrap();
    let tf_stage = &report["pipeline"]["stages"][1];
    assert_eq!(tf_stage["id"], "tokenfold");
    let tf_in = tf_stage["input_bytes"].as_u64().unwrap();
    let tf_out = tf_stage["output_bytes"].as_u64().unwrap();
    // The tokenfold stage saw the post-filter input (8 bytes smaller than raw), not the raw output.
    assert_eq!(
        tf_in,
        raw_bytes - 8,
        "tokenfold stage must measure the post-filter compress input, not raw command output"
    );
    // Its byte savings therefore reflect only tokenfold's own work (input - output), never the
    // filter's reduction.
    assert_eq!(tf_stage["saved_bytes"].as_u64().unwrap(), tf_in - tf_out);
}
