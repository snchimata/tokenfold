use std::{
    fs,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};
use tokenfold_core::retrieval_store::{
    RetrievalOutcome, RetrievalStore, RetrievalStrategy, RetrievedOriginal, hex_sha256,
};

fn temp_root(case: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "tokenfold-batch-{case}-{}-{stamp}",
        std::process::id()
    ));
    fs::create_dir(&root).unwrap();
    root
}

#[test]
fn gc_recovers_an_interrupted_writer_only_after_process_exit() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    const ROOT: &str = "TOKENFOLD_TEST_INTERRUPTED_WRITER";
    let hash = hex_sha256(b"pending");
    if let Some(root) = std::env::var_os(ROOT) {
        // Model a publisher interrupted after staging, before either rename.
        let root = PathBuf::from(root);
        let lock = fs::File::options()
            .read(true)
            .write(true)
            .open(root.join(".tokenfold.lock"))
            .unwrap();
        lock.lock().unwrap();
        let pid = std::process::id();
        let stage = root.join("work").join(format!(".{hash}.bin.{pid}.0.tmp"));
        fs::write(stage, b"partial").unwrap();
        eprintln!("staged");
        // Child::wait closes stdin. Exit without unwinding the lock guard.
        std::io::stdin().read_line(&mut String::new()).unwrap();
        std::process::exit(77);
    }

    let root = temp_root("interrupted");
    let store = RetrievalStore::filesystem(&root);
    let live = store.store(b"live", "work", None).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "gc_recovers_an_interrupted_writer_only_after_process_exit",
            "--nocapture",
        ])
        .env(ROOT, &root)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut ready = String::new();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    stderr.read_line(&mut ready).unwrap();
    assert_eq!(ready.trim(), "staged");
    assert!(store.try_gc(None, || false).unwrap().is_none());
    assert_eq!(child.wait().unwrap().code(), Some(77));

    let dir = root.join("work");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
    assert!(store.try_gc(None, || false).unwrap().is_some());
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
    assert_eq!(store.retrieve(&hash, "work"), RetrievalOutcome::Missing);
    assert_eq!(
        store.retrieve(&live.hash, "work"),
        RetrievalOutcome::Found(b"live".to_vec())
    );
    assert_eq!(store.store(b"pending", "work", None).unwrap().hash, hash);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn large_filesystem_batch_rolls_back_a_late_conflict_then_retries_in_order() {
    let root = temp_root("rollback");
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
    let root = temp_root("duplicate");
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

#[test]
fn republishing_independent_rows_repairs_bytes_and_extends_provenance_and_ttl() {
    let root = temp_root("republish");
    let store = RetrievalStore::filesystem(&root);
    let rows: Vec<_> = (0..64).map(|i| format!("build row {i:02}")).collect();
    let mut entries: Vec<_> = rows
        .iter()
        .map(|row| (row.as_bytes(), "work", None))
        .collect();
    entries[1].2 = Some(0);
    let first = RetrievalStrategy::new("json_prune", "1.0.0");
    let second = RetrievalStrategy::new("json_prune", "2.0.0");
    let markers = store
        .store_batch_with_strategy_until(&entries, None, Some(&first), || false)
        .unwrap()
        .unwrap();
    let path = |i: usize| root.join("work").join(format!("{}.bin", markers[i].hash));
    fs::write(path(0), rows[1].as_bytes()).unwrap(); // Same size, different bytes.
    #[cfg(unix)]
    for i in [32, 63] {
        let target = root.join(format!("target-{i}"));
        // A link must be replaced even when its target already has the expected bytes.
        fs::write(&target, rows[32].as_bytes()).unwrap();
        fs::remove_file(path(i)).unwrap();
        std::os::unix::fs::symlink(target, path(i)).unwrap();
    }
    let linked = root.join("external");
    fs::hard_link(path(2), &linked).unwrap();
    #[cfg(unix)]
    let original = fs::File::open(path(3)).unwrap();
    entries[1].2 = None;
    let published = store
        .store_batch_with_strategy_until(&entries, None, Some(&second), || false)
        .unwrap()
        .unwrap();
    assert_eq!(published.len(), rows.len());
    // A retained external alias must not be able to modify a republished original.
    fs::write(linked, b"changed").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(
            original.metadata().unwrap().ino(),
            fs::metadata(path(3)).unwrap().ino()
        );
    }
    #[cfg(unix)]
    for i in [32, 63] {
        assert!(fs::symlink_metadata(path(i)).unwrap().is_file());
        assert_eq!(
            fs::read(root.join(format!("target-{i}"))).unwrap(),
            rows[32].as_bytes()
        );
    }
    let reopened = RetrievalStore::filesystem(&root);
    assert_eq!(reopened.gc(None).unwrap().expired_removed, 0);
    for (marker, row) in published.iter().zip(rows) {
        assert_eq!(marker.hash, hex_sha256(row.as_bytes()));
        assert_eq!(
            reopened.retrieve_with_metadata_authorized(&marker.hash, "work", &[], None),
            RetrievalOutcome::Found(RetrievedOriginal {
                bytes: row.into_bytes(),
                strategies: vec![first.clone(), second.clone()],
            })
        );
    }
    fs::remove_dir_all(root).unwrap();
}
