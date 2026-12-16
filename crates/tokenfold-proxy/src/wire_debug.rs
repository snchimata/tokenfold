use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use tokenfold_core::{measurement::opaque_id, private_file, safety::parse_unambiguous_json};

const LIMIT: usize = 64;
const MAX_INPUT: usize = 256 * 1024;

pub(crate) struct WireDebug {
    root: PathBuf,
    next: AtomicUsize,
    _lock: File,
}

impl WireDebug {
    pub(crate) fn open(root: &Path) -> io::Result<Self> {
        let root = fs::canonicalize(root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = root.metadata()?;
            if meta.uid() != private_file::effective_uid() || meta.mode() & 0o077 != 0 {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            #[cfg(target_os = "macos")]
            private_file::verify_no_extended_acl(&File::open(&root)?)?;
        }
        let lock = private_file::open(&root.join(".tokenfold-wire.lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        Ok(Self {
            root,
            next: AtomicUsize::new(0),
            _lock: lock,
        })
    }

    pub(crate) fn snapshot(&self, id: &str, before: &[u8], after: &[u8]) -> Option<Vec<u8>> {
        if self.next.load(Ordering::Relaxed) >= LIMIT {
            return None;
        }
        snapshot(id, before, after)
    }

    // Fixed create-only slots bound total storage across restarts without deleting user files.
    pub(crate) fn publish(&self, bytes: &[u8]) {
        while let Ok(slot) = self
            .next
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |i| {
                (i < LIMIT).then_some(i + 1)
            })
        {
            let path = self.root.join(format!("{slot:03}.wire.json"));
            match private_file::create_new(&path).and_then(|mut file| file.write_all(bytes)) {
                Ok(()) => return,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                _ => {
                    self.next.store(LIMIT, Ordering::Relaxed);
                    eprintln!("warning: stopped writing wire snapshots after a file error");
                    return;
                }
            }
        }
    }
}

fn snapshot(id: &str, before: &[u8], after: &[u8]) -> Option<Vec<u8>> {
    fn view(bytes: &[u8]) -> Option<Value> {
        if bytes.len() > MAX_INPUT {
            return None;
        }
        let value = parse_unambiguous_json(bytes).ok()?;
        value.as_object()?;
        let mut remaining = 512usize;
        Some(json!({"bytes": bytes.len(), "shape": shape(value, &mut remaining)?}))
    }
    let record = json!({"request_id":opaque_id(id), "before":view(before)?, "after":view(after)?});
    let bytes = serde_json::to_vec(&record).ok()?;
    (bytes.len() <= 64 * 1024).then_some(bytes)
}

// Never copy attacker-controlled literals or arbitrary object keys, even on unknown schemas.
fn shape(value: Value, remaining: &mut usize) -> Option<Value> {
    *remaining = remaining.checked_sub(1)?;
    Some(match value {
        Value::Object(fields) => {
            let mut out = serde_json::Map::new();
            for (index, (key, value)) in fields.into_iter().enumerate() {
                let name = match key.as_str() {
                    "messages" | "input" | "system" | "instructions" | "role" | "content"
                    | "contents" | "parts" | "text" | "type" | "tools" | "tool_calls"
                    | "output" | "model" | "stream" | "cache_control" | "function" | "name"
                    | "arguments" | "result" | "metadata" => key,
                    _ => format!("#{index}"),
                };
                out.insert(name, shape(value, remaining)?);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|v| shape(v, remaining))
                .collect::<Option<_>>()?,
        ),
        Value::String(text) => json!({"string_bytes":text.len()}),
        Value::Number(_) => json!("number"),
        Value::Bool(_) => json!("boolean"),
        Value::Null => Value::Null,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_slots_do_not_overwrite_or_reset_across_restarts() {
        let dir = std::env::temp_dir().join(format!("tf-wire-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(WireDebug::open(&dir).is_err());
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        WireDebug::open(&dir).unwrap().publish(b"first");
        let debug = WireDebug::open(&dir).unwrap();
        assert!(WireDebug::open(&dir).is_err());
        for _ in 0..LIMIT {
            debug.publish(b"later");
        }
        assert_eq!(fs::read(dir.join("000.wire.json")).unwrap(), b"first");
        assert_eq!(fs::read(dir.join("063.wire.json")).unwrap(), b"later");
        assert!(!dir.join("064.wire.json").exists());
        drop(debug);
        for i in 0..LIMIT {
            fs::remove_file(dir.join(format!("{i:03}.wire.json"))).unwrap();
        }
        fs::remove_file(dir.join(".tokenfold-wire.lock")).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn snapshots_reject_ambiguous_and_unbounded_inputs() {
        let json = br#"{"messages":[{"content":"secret"}]}"#;
        for invalid in [
            br#"{"x":1,"x":2}"#.as_slice(),
            &vec![b' '; MAX_INPUT + 1],
            &serde_json::to_vec(&json!({"items":vec![0;512]})).unwrap(),
        ] {
            assert!(snapshot("id", invalid, json).is_none());
            assert!(snapshot("id", json, invalid).is_none());
        }
        let bytes = snapshot("id", json, b"{}").unwrap();
        let saved: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            saved["before"]["shape"]["messages"][0]["content"]["string_bytes"],
            6
        );
        assert_eq!(saved["after"]["bytes"], 2);
    }
}
