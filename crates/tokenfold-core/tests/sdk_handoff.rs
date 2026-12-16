use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};
use tokenfold_core::sdk::SdkClient;

struct StoreDir(PathBuf);
impl StoreDir {
    fn new() -> Self {
        // Parallel tests can share one system clock tick on Windows.
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        Self(std::env::temp_dir().join(format!(
            "tokenfold-handoff-{}-{stamp}-{id}",
            std::process::id()
        )))
    }

    fn client(&self, namespace: &str) -> SdkClient {
        SdkClient::open(
            &json!({
                "store": true, "namespace": namespace, "data_dir": self.0,
            })
            .to_string(),
        )
        .unwrap()
    }
}
impl Drop for StoreDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn handoff(client: &SdkClient, wire: Value) -> Value {
    serde_json::from_str(&client.handoff_json(&wire.to_string()).unwrap()).unwrap()
}

fn code(client: &SdkClient, wire: Value) -> Value {
    handoff(client, wire)["error"]["code"].clone()
}

#[test]
fn shared_context_round_trips_a_typed_value_across_clients() {
    let dir = StoreDir::new();
    let writer = dir.client("project");
    let value = json!({"z": [null, false, 42, "日本語"], "a": {"kept": true}});
    assert_eq!(
        handoff(
            &writer,
            json!({"op": "save", "key": "task-A", "value": value})
        ),
        json!({"key": "task-A", "output": r#"{"z":[null,false,42,"日本語"],"a":{"kept":true}}"#})
    );
    drop(writer);
    let reader = dir.client("project");
    assert_eq!(
        handoff(&reader, json!({"op": "load", "key": "task-A"})),
        json!({"value": value})
    );
    assert_eq!(
        handoff(&reader, json!({"op": "keys"})),
        json!({"keys": ["task-A"]})
    );
    let other = dir.client("other");
    assert_eq!(
        code(&other, json!({"op": "load", "key": "task-A"})),
        "not_found"
    );
    assert_eq!(handoff(&other, json!({"op": "keys"})), json!({"keys": []}));
    assert_eq!(
        handoff(&reader, json!({"op": "delete", "key": "task-A"})),
        json!({"deleted": true})
    );
    assert_eq!(
        code(
            &dir.client("project"),
            json!({"op": "load", "key": "task-A"})
        ),
        "not_found"
    );
}

#[test]
fn shared_context_requires_store_and_refuses_sensitive_content_without_creating_it() {
    let dir = StoreDir::new();
    let storeless = SdkClient::open("{}").unwrap();
    assert_eq!(
        code(&storeless, json!({"op": "save", "value": true})),
        "needs_store"
    );
    let client = dir.client("project");
    let synthetic = format!("ghp_{}", "a".repeat(36));
    assert_eq!(
        code(
            &client,
            json!({"op": "save", "value": {"api_key": synthetic}})
        ),
        "secret_detected"
    );
    assert_eq!(
        code(
            &client,
            json!({"op": "save", "key": synthetic, "value": false})
        ),
        "secret_detected"
    );
    let escaped = r#"{"value":"\u0067hp_synthetic_store_never_a_key"}"#;
    for value in [json!(escaped), json!({(escaped): true})] {
        assert_eq!(
            code(&client, json!({"op": "save", "value": value})),
            "secret_detected"
        );
    }
    for key in ["../other", "a/b", "", "a.", "[tokenfold:retrieve hash=x]"] {
        assert_eq!(
            code(&client, json!({"op": "save", "key": key, "value": false})),
            "bad_option"
        );
    }
    assert_eq!(
        code(&client, json!({"op": "save", "value": false, "ttl": 0})),
        "bad_option"
    );
    assert_eq!(
        code(
            &client,
            json!({"op": "save", "value": 9_007_199_254_740_992u64})
        ),
        "not_json"
    );
    assert_eq!(handoff(&client, json!({"op": "keys"})), json!({"keys": []}));
    assert!(!dir.0.exists());
}

#[test]
fn legacy_handoff_secrets_are_not_returned_or_silently_deleted() {
    use tokenfold_core::retrieval_store::hex_sha256;
    let dir = StoreDir::new();
    let client = dir.client("project");
    let key = "old";
    assert_eq!(
        handoff(&client, json!({"op":"save","key":key,"value":true}))["key"],
        key
    );
    let file = dir
        .0
        .join("retrieve/.handoff-v1")
        .join(hex_sha256(b"project"))
        .join(hex_sha256(key.as_bytes()))
        .with_extension("tfh");
    let record = fs::read_to_string(&file).unwrap();
    let header = record.split_once('\n').unwrap().0;
    let legacy = json!({"text": r#"{"value":"\u0067hp_synthetic_store_never_a_key"}"#});
    let bytes = format!("{header}\n{legacy}");
    fs::write(&file, &bytes).unwrap();
    let result = handoff(&client, json!({"op":"load","key":key}));
    assert_eq!(result["error"]["code"], "secret_detected");
    assert!(!result.to_string().contains("synthetic_store"));
    assert_eq!(fs::read_to_string(&file).unwrap(), bytes);
    assert_eq!(
        handoff(&client, json!({"op":"delete","key":key}))["deleted"],
        true
    );
}

#[test]
fn shared_context_reports_expiry_and_keeps_strings_exact() {
    let dir = StoreDir::new();
    let client = dir.client("project");
    let value = " {\"n\":1}\n";
    let result = handoff(&client, json!({"op": "save", "value": value, "ttl": 1}));
    let generated = result["key"].as_str().unwrap();
    assert!(!generated.is_empty());
    assert_eq!(result["output"], value);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        if code(&client, json!({"op": "load", "key": generated})) == "expired" {
            assert_eq!(handoff(&client, json!({"op": "keys"})), json!({"keys": []}));
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("handoff entry did not expire");
}

#[test]
fn shared_context_cap_is_namespace_scoped_and_does_not_evict_live_keys() {
    let dir = StoreDir::new();
    std::thread::scope(|scope| {
        for worker in 0..2 {
            let dir = &dir;
            scope.spawn(move || {
                let client = dir.client("project");
                for i in 0..64 {
                    let key = format!("task-{worker}-{i}");
                    assert_eq!(
                        handoff(&client, json!({"op":"save","key":key,"value":i}))["key"],
                        key
                    );
                }
            });
        }
    });
    let client = dir.client("project");
    assert_eq!(
        code(&client, json!({"op":"save","key":"overflow","value":null})),
        "store_full"
    );
    assert_eq!(
        handoff(&client, json!({"op":"keys"}))["keys"]
            .as_array()
            .unwrap()
            .len(),
        128
    );
    assert_eq!(
        handoff(&client, json!({"op":"load","key":"task-0-0"}))["value"],
        0
    );
    assert_eq!(
        handoff(&client, json!({"op":"save","key":"task-0-0","value":99}))["key"],
        "task-0-0"
    );
    let other = dir.client("other");
    assert_eq!(
        handoff(&other, json!({"op":"save","key":"overflow","value":null}))["key"],
        "overflow"
    );
}

#[test]
fn handoff_delete_does_not_delete_the_same_named_retrieval_digest() {
    use tokenfold_core::retrieval_store::{RetrievalOutcome, RetrievalStore};

    let dir = StoreDir::new();
    let client = dir.client("project");
    let store = RetrievalStore::filesystem(dir.0.join("retrieve"));
    let payload = br#"{"task":"preserve evidence"}"#;
    let digest = store.store(payload, "project", None).unwrap();
    let value: Value = serde_json::from_slice(payload).unwrap();

    assert_eq!(
        handoff(
            &client,
            json!({"op":"save","key":digest.hash,"value":value})
        )["key"],
        digest.hash
    );
    assert_eq!(
        handoff(&client, json!({"op":"delete","key":digest.hash}))["deleted"],
        true
    );
    assert_eq!(
        code(&client, json!({"op":"load","key":digest.hash})),
        "not_found"
    );
    assert_eq!(
        store.retrieve(&digest.hash, "project"),
        RetrievalOutcome::Found(payload.to_vec())
    );
}

#[test]
fn oversized_handoff_is_refused_before_creating_store_files() {
    let dir = StoreDir::new();
    let client = dir.client("project");
    let oversized = "a".repeat(1024 * 1024);
    assert_eq!(
        code(&client, json!({"op":"save","value":oversized})),
        "too_large"
    );
    assert!(!dir.0.exists());
}
