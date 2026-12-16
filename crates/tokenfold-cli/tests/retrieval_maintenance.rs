use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use tokenfold_core::retrieval_store::{RetrievalOutcome, RetrievalStore};

fn scratch() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let root = std::env::temp_dir().join(format!(
        "tokenfold-retrieval-maintenance-{}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        NEXT.fetch_add(1, Ordering::Relaxed),
    ));
    std::fs::create_dir(&root).unwrap();
    root
}

fn command(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tokenfold"));
    command
        .current_dir(root)
        .env("TOKENFOLD_RETRIEVAL_BACKEND", "filesystem");
    command
}

fn body(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn retrieval_operator_leases_protect_an_original_until_the_last_holder_releases() {
    let root = scratch();
    let data = root.join("store");
    let store = RetrievalStore::filesystem(&data);
    let marker = store
        .store(b"opaque lease fixture", "default", Some(0))
        .unwrap();
    let run = |args: &[&str]| {
        command(&root)
            .args(["--json", "retrieve"])
            .args(args)
            .arg("--retrieval-store")
            .arg(&data)
            .output()
            .unwrap()
    };
    let retain = |id, seconds| {
        body(run(&[
            "lease",
            &marker.hash,
            "--holder",
            id,
            "--retain-secs",
            seconds,
        ]))
    };
    let release = |id| body(run(&["release", &marker.hash, "--holder", id]));
    let first = retain("owner-a", "3600");
    assert_eq!(first["status"], "leased");
    assert_eq!(
        retain("owner-a", "1")["retain_until_unix"],
        first["retain_until_unix"]
    );
    assert_eq!(retain("owner-b", "3600")["status"], "leased");
    assert_eq!(body(run(&["gc"]))["retained_protected"], 1);
    assert_eq!(release("owner-a")["status"], "released");
    assert_eq!(release("owner-a")["status"], "not_held");
    assert_eq!(
        store.retrieve(&marker.hash, "default"),
        RetrievalOutcome::Found(b"opaque lease fixture".to_vec())
    );
    assert_eq!(release("owner-b")["status"], "released");
    assert_eq!(body(run(&["gc"]))["expired_removed"], 1);
    assert_eq!(
        store.retrieve(&marker.hash, "default"),
        RetrievalOutcome::Expired
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn retrieval_operator_leases_refuse_untrusted_targets_without_opening_the_store() {
    let root = scratch();
    let trusted = root.join("owner.toml");
    std::fs::write(
        &trusted,
        "[retrieval]\nauthorized_namespaces = ['default']\n",
    )
    .unwrap();
    let data = root.join("not-opened");
    let hash = "a".repeat(64);
    let denied = command(&root)
        .arg("--config")
        .arg(&trusted)
        .args([
            "retrieve",
            "release",
            &hash,
            "--holder",
            "owner",
            "--retrieval-namespace",
            "private",
            "--retrieval-store",
        ])
        .arg(&data)
        .output()
        .unwrap();
    assert_eq!(denied.status.code(), Some(8));
    assert!(denied.stdout.is_empty());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("not authorized"));
    assert!(!data.exists());

    std::fs::write(
        root.join("tokenfold.toml"),
        "[retrieval]\nnamespace = 'private'\n",
    )
    .unwrap();
    let denied = command(&root)
        .args([
            "retrieve",
            "lease",
            &hash,
            "--holder",
            "owner",
            "--retain-secs",
            "60",
            "--retrieval-store",
        ])
        .arg(&data)
        .output()
        .unwrap();
    assert!(!denied.status.success());
    assert!(
        String::from_utf8_lossy(&denied.stderr)
            .contains("auto-discovered project retrieval settings")
    );
    assert!(!data.exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn retrieval_release_reports_unreadable_metadata_instead_of_no_lease() {
    let root = scratch();
    let data = root.join("store");
    let store = RetrievalStore::filesystem(&data);
    let marker = store.store(b"retained fixture", "default", None).unwrap();
    store
        .acquire_lease(&marker.hash, "default", "owner", 60)
        .unwrap();
    let metadata = data
        .join("default")
        .join(format!("{}.meta.json", marker.hash));
    std::fs::write(&metadata, "interrupted metadata").unwrap();

    let output = command(&root)
        .args([
            "--json",
            "retrieve",
            "release",
            &marker.hash,
            "--holder",
            "owner",
            "--retrieval-store",
        ])
        .arg(&data)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert_eq!(
        std::fs::read_to_string(metadata).unwrap(),
        "interrupted metadata"
    );
    std::fs::remove_dir_all(root).unwrap();
}
