use std::{
    fs,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};
use tokenfold_adapters::{observation::compress_local_in_session, session::SessionLedger};
use tokenfold_core::{
    CompressionInput, CompressionPolicy, DecodeFormat, Fidelity, InputFormat, decode,
};

#[test]
fn date_drift_preview_preserves_selected_bytes_without_committing_the_session() {
    const SESSION: &str = "fixture-session";
    const COMMITTED: &str = "already forwarded synthetic result";
    const DATE: &str = "2024-02-29";
    let system = format!("Synthetic inventory snapshot: {DATE}.");
    let rows: Vec<_> = (0..16)
        .map(|id| json!({"id":id,"status":"ready","label":"synthetic queue item"}))
        .collect();
    let raw = serde_json::to_vec(&json!({
        "model":"claude-sonnet-4-6",
        "system":[{"type":"text","text":system,"cache_control":{"type":"ephemeral"}}],
        "messages":[
            {"role":"user","content":"Check the fixture queue."},
            {"role":"assistant","content":[{"type":"tool_use","id":"fixture","name":"queue","input":{}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"fixture",
                "content":serde_json::to_string_pretty(&rows).unwrap()}]},
        ],
    }))
    .unwrap();
    let root = std::env::temp_dir().join(format!(
        "tokenfold-cache-drift-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&root).unwrap();
    let path = root.join("ledger.json");
    let ledger = SessionLedger::open_persistent(&path, Duration::from_secs(300), 8).unwrap();
    ledger.commit(Some(SESSION), &[COMMITTED.into()], Instant::now());
    let before = fs::read(&path).unwrap();
    let modified = fs::metadata(&path).unwrap().modified().unwrap();

    let policy = |preview| {
        CompressionPolicy::builder()
            .fidelity(Fidelity::Lossless)
            .preview(preview)
            .build()
            .unwrap()
    };
    let run = |preview| {
        compress_local_in_session(
            CompressionInput {
                format: InputFormat::AnthropicJson,
                bytes: raw.clone(),
            },
            &policy(preview),
            "/v1/compress",
            Some((&ledger, SESSION)),
        )
        .unwrap()
    };

    let preview = run(true);
    let cache = preview
        .report
        .cache
        .as_ref()
        .expect("expected date advisory");
    assert_eq!(cache.boundary_kind.as_deref(), Some("anthropic_system"));
    assert!(cache.prefix_byte_identical);
    assert!(cache.protected_bytes > 0);
    assert_eq!(
        preview.bytes[..cache.protected_bytes],
        raw[..cache.protected_bytes]
    );
    assert_eq!(cache.warnings.len(), 1);
    assert!(!serde_json::to_string(cache).unwrap().contains(DATE));
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
    assert!(ledger.is_committed(Some(SESSION), COMMITTED, Instant::now()));

    let output: Value = serde_json::from_slice(&preview.bytes).unwrap();
    let result = output["messages"][2]["content"][0]["content"]
        .as_str()
        .unwrap();
    let decoded = decode(result.as_bytes(), DecodeFormat::Json).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&decoded).unwrap(),
        json!(rows)
    );
    assert!(!ledger.is_committed(Some(SESSION), result, Instant::now()));

    let actual = run(false);
    assert!(actual.report.cache.is_none());
    assert!(
        actual.bytes.len() < raw.len(),
        "the normal tool edit must apply"
    );
    assert_eq!(
        preview.bytes, actual.bytes,
        "the advisory must not steer selection"
    );
    assert_eq!(
        preview.report.compressed_tokens,
        actual.report.compressed_tokens
    );
    assert_ne!(
        fs::read(&path).unwrap(),
        before,
        "ordinary optimize commits verified history"
    );
    assert!(ledger.is_committed(Some(SESSION), result, Instant::now()));

    drop(ledger);
    fs::remove_file(path.with_extension("ledger-lock")).unwrap();
    fs::remove_file(path).unwrap();
    fs::remove_dir(root).unwrap();
}
