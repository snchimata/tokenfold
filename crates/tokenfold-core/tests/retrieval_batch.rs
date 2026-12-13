use std::{
    fs,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};
use tokenfold_core::retrieval_store::{
    RetrievalOutcome, RetrievalStore, RetrievalStrategy, RetrievedOriginal, hex_sha256,
};

fn temp_root() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("tokenfold-batch-{}-{stamp}", std::process::id()));
    fs::create_dir(&root).unwrap();
    root
}

#[test]
fn large_filesystem_batch_rolls_back_a_late_conflict_then_retries_in_order() {
    let root = temp_root();
    let store = RetrievalStore::filesystem(&root);
    let rows: Vec<_> = (0..129).map(|i| format!("original row {i}")).collect();
    let entries: Vec<_> = rows
        .iter()
        .map(|row| (row.as_bytes(), "work", None))
        .collect();
    let existing = store.store(entries[0].0, "work", None).unwrap();
    let dir = root.join("work");
    let metadata = dir.join(format!("{}.meta.json", existing.hash));
    let before = fs::read(&metadata).unwrap();

    // Block a late data rename, not preflight validation. Other workers may have finished.
    let conflict = dir.join(format!("{}.bin", hex_sha256(entries[124].0)));
    fs::create_dir(&conflict).unwrap();
    let strategy = RetrievalStrategy::new("json_prune", "1.0.0");
    assert!(
        store
            .store_batch_with_strategy_until(&entries, None, Some(&strategy), || false)
            .is_err()
    );
    fs::remove_dir(conflict).unwrap();
    assert_eq!(fs::read(metadata).unwrap(), before);
    assert_eq!(
        store.retrieve(&existing.hash, "work"),
        RetrievalOutcome::Found(entries[0].0.to_vec())
    );
    for (bytes, _, _) in &entries[1..] {
        assert_eq!(
            store.retrieve(&hex_sha256(bytes), "work"),
            RetrievalOutcome::Missing
        );
    }
    assert_eq!(
        fs::read_dir(&dir).unwrap().count(),
        2,
        "only the prior pair may remain"
    );

    let markers = store.store_batch(&entries).unwrap();
    assert_eq!(markers.len(), entries.len());
    let reopened = RetrievalStore::filesystem(&root);
    for (marker, row) in markers.iter().zip(rows) {
        assert_eq!(marker.hash, hex_sha256(row.as_bytes()));
        assert_eq!(
            reopened.retrieve(&marker.hash, "work"),
            RetrievalOutcome::Found(row.into_bytes())
        );
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn distant_duplicate_keys_merge_provenance_in_input_order() {
    let root = temp_root();
    let store = RetrievalStore::filesystem(&root);
    let rows: Vec<_> = (0..128).map(|i| format!("row {i}")).collect();
    let mut entries: Vec<_> = rows
        .iter()
        .map(|row| (row.as_bytes(), "work", None))
        .collect();
    entries.push(entries[0]);
    let first = RetrievalStrategy::new("first", "1.0.0");
    let last = RetrievalStrategy::new("last", "2.0.0");
    let markers = store
        .store_batch_with_entry_strategies_until(
            &entries,
            None,
            |i| {
                if i == 0 {
                    Some(first.clone())
                } else if i == rows.len() {
                    Some(last.clone())
                } else {
                    None
                }
            },
            || false,
        )
        .unwrap()
        .unwrap();
    assert_eq!(markers.len(), entries.len());
    assert_eq!(markers[0].hash, markers[rows.len()].hash);
    assert_eq!(
        store.retrieve_with_metadata_authorized(&markers[0].hash, "work", &[], None),
        RetrievalOutcome::Found(RetrievedOriginal {
            bytes: entries[0].0.to_vec(),
            strategies: vec![first, last]
        })
    );
    fs::remove_dir_all(root).unwrap();
}
