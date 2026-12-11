//! Best-effort cache for already-proven, lossless unit proposals, not request replay.

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub(crate) const MAX_UNIT_BYTES: usize = 16 * 1024;
const MAX_ENTRIES: usize = 64;
const MAX_SNAPSHOT_BYTES: u64 = 7 * 1024 * 1024;
const SNAPSHOT_KIND: &str = "tokenfold-recompression-cache:1";

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    key: String,
    inserted_ms: u64,
    text_sha256: String,
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    kind: String,
    entries: VecDeque<Entry>,
}

#[derive(Debug)]
struct Disk {
    path: PathBuf,
    lock: File,
}

impl Drop for Disk {
    fn drop(&mut self) {
        // Closing alone may keep the lock live while a forked child has a descriptor.
        let _ = self.lock.unlock();
    }
}

#[derive(Debug)]
pub(crate) struct RecompressionCache {
    ttl: Duration,
    entries: Mutex<VecDeque<Entry>>,
    disk: Option<Disk>,
    #[cfg(test)]
    hits: std::sync::atomic::AtomicUsize,
}

impl RecompressionCache {
    pub(crate) fn new(session_ttl: Duration) -> Self {
        Self {
            ttl: session_ttl.min(Duration::from_secs(300)),
            entries: Mutex::default(),
            disk: None,
            #[cfg(test)]
            hits: Default::default(),
        }
    }

    pub(crate) fn with_disk(mut self, directory: &Path) -> Result<Self, std::io::Error> {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.recursive(true).create(directory)?;
        let lock = private_options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(directory.join("recompression-v1.lock"))?;
        lock.try_lock().map_err(std::io::Error::other)?;
        let disk = Disk {
            path: directory.join("recompression-v1.json"),
            lock,
        };
        match File::open(&disk.path) {
            Ok(file) => {
                let mut bytes = Vec::new();
                file.take(MAX_SNAPSHOT_BYTES + 1).read_to_end(&mut bytes)?;
                if bytes.len() as u64 > MAX_SNAPSHOT_BYTES {
                    return Err(std::io::Error::other("oversized recompression cache"));
                }
                let mut snapshot: Snapshot =
                    serde_json::from_slice(&bytes).map_err(std::io::Error::other)?;
                if snapshot.kind != SNAPSHOT_KIND
                    || snapshot.entries.len() > MAX_ENTRIES
                    || snapshot.entries.iter().any(|entry| {
                        entry.text.len() > MAX_UNIT_BYTES
                            || entry.key.len() != 64
                            || !entry.key.bytes().all(|byte| byte.is_ascii_hexdigit())
                            || entry.text_sha256
                                != tokenfold_core::retrieval_store::hex_sha256(
                                    entry.text.as_bytes(),
                                )
                    })
                {
                    return Err(std::io::Error::other("invalid recompression cache"));
                }
                let now = now_ms().ok_or_else(|| std::io::Error::other("invalid cache clock"))?;
                snapshot.entries.retain(|entry| self.live(entry, now));
                self.entries = Mutex::new(snapshot.entries);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
        // Only the completed snapshot is authoritative. Clean a torn stage under the owner lock.
        let pending = disk.path.with_extension("pending");
        match fs::symlink_metadata(&pending) {
            Ok(metadata) if metadata.file_type().is_file() => fs::remove_file(pending)?,
            Ok(_) => return Err(std::io::Error::other("invalid recompression cache stage")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
        self.disk = Some(disk);
        Ok(self)
    }

    pub(crate) fn get(&self, key: &str) -> Option<String> {
        self.get_at(key, now_ms()?)
    }

    fn get_at(&self, key: &str, now: u64) -> Option<String> {
        let mut entries = self.entries.try_lock().ok()?;
        entries.retain(|entry| self.live(entry, now));
        let index = entries.iter().position(|entry| entry.key == key)?;
        let entry = entries.remove(index)?;
        let text = entry.text.clone();
        entries.push_back(entry);
        #[cfg(test)]
        self.hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Some(text)
    }

    pub(crate) fn insert(&self, key: String, text: String, allow_disk: bool) {
        if let Some(now) = now_ms() {
            self.insert_at(key, text, now, allow_disk);
        }
    }

    fn insert_at(&self, key: String, text: String, now: u64, allow_disk: bool) {
        if self.ttl.is_zero() || text.len() > MAX_UNIT_BYTES {
            return;
        }
        let Ok(mut entries) = self.entries.try_lock() else {
            return;
        };
        entries.retain(|entry| self.live(entry, now) && entry.key != key);
        if entries.len() == MAX_ENTRIES {
            entries.pop_front();
        }
        entries.push_back(Entry {
            key,
            inserted_ms: now,
            text_sha256: tokenfold_core::retrieval_store::hex_sha256(text.as_bytes()),
            text,
        });
        // A timed request may use memory but is never required to wait for file I/O.
        if allow_disk && let Some(disk) = &self.disk {
            let _ = disk.save(&entries);
        }
    }

    fn live(&self, entry: &Entry, now: u64) -> bool {
        now.checked_sub(entry.inserted_ms)
            .is_some_and(|age| Duration::from_millis(age) < self.ttl)
    }

    #[cfg(test)]
    pub(crate) fn hits(&self) -> usize {
        self.hits.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl Disk {
    fn save(&self, entries: &VecDeque<Entry>) -> std::io::Result<()> {
        #[derive(Serialize)]
        struct Body<'a> {
            kind: &'static str,
            entries: &'a VecDeque<Entry>,
        }
        let pending = self.path.with_extension("pending");
        let file = private_options()
            .create_new(true)
            .write(true)
            .open(&pending)?;
        let write = (|| {
            let mut file = std::io::BufWriter::new(file);
            serde_json::to_writer(
                &mut file,
                &Body {
                    kind: SNAPSHOT_KIND,
                    entries,
                },
            )?;
            std::io::Write::flush(&mut file)?;
            file.get_ref().sync_all()?;
            drop(file);
            fs::rename(&pending, &self.path)
        })();
        if write.is_err() {
            let _ = fs::remove_file(&pending);
        }
        write
    }
}

fn private_options() -> OpenOptions {
    #[allow(unused_mut)]
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

fn now_ms() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_millis()
        .try_into()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(index: usize) -> String {
        format!("{index:064x}")
    }

    #[test]
    fn cache_evicts_the_least_recently_used_and_reads_do_not_renew_ttl() {
        let cache = RecompressionCache::new(Duration::from_millis(10));
        for index in 0..MAX_ENTRIES {
            cache.insert_at(key(index), index.to_string(), 10, false);
        }
        assert_eq!(cache.get_at(&key(0), 15).as_deref(), Some("0"));
        cache.insert_at(key(MAX_ENTRIES), "new".into(), 15, false);
        assert!(cache.get_at(&key(1), 16).is_none());
        assert_eq!(cache.get_at(&key(0), 19).as_deref(), Some("0"));
        assert!(cache.get_at(&key(0), 20).is_none());
        assert!(cache.get_at(&key(MAX_ENTRIES), 21).is_some());
        cache.insert_at(key(999), "x".repeat(MAX_UNIT_BYTES + 1), 21, true);
        assert!(cache.get_at(&key(999), 21).is_none());
    }

    #[test]
    fn private_snapshot_restores_verified_entries_without_replaying_timed_writes() {
        let directory = std::env::temp_dir().join(format!(
            "tokenfold-unit-cache-{}-{}",
            std::process::id(),
            now_ms().unwrap()
        ));
        let open = || RecompressionCache::new(Duration::from_secs(30)).with_disk(&directory);
        let cache = open().unwrap();
        assert!(open().is_err(), "cache directory must have one owner");
        cache.insert(key(1), "retained".into(), true);
        cache.insert(
            key(2),
            "memory only until a later persisted insert".into(),
            false,
        );
        assert!(cache.get(&key(2)).is_some());
        // Model the open-file description still being held between fork and exec.
        #[cfg(unix)]
        let inherited = cache.disk.as_ref().unwrap().lock.try_clone().unwrap();
        drop(cache);
        let cache = open().unwrap();
        #[cfg(unix)]
        drop(inherited);
        assert_eq!(cache.get(&key(1)).as_deref(), Some("retained"));
        assert!(cache.get(&key(2)).is_none());
        drop(cache);
        let file = directory.join("recompression-v1.json");
        let snapshot = fs::read_to_string(&file)
            .unwrap()
            .replace("retained", "corrupted");
        fs::write(&file, snapshot).unwrap();
        assert!(open().is_err(), "a corrupt entry must not survive startup");
        fs::remove_file(file).unwrap();
        fs::remove_file(directory.join("recompression-v1.lock")).unwrap();
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn recompression_cache_recovers_from_interrupted_snapshot_write() {
        let directory = std::env::temp_dir().join(format!(
            "tokenfold-unit-cache-interrupted-{}-{}",
            std::process::id(),
            now_ms().unwrap()
        ));
        let open = || RecompressionCache::new(Duration::from_secs(300)).with_disk(&directory);
        let cache = open().unwrap();
        cache.insert(key(1), "previous snapshot".into(), true);
        drop(cache);
        let published = directory.join("recompression-v1.json");
        let previous = fs::read(&published).unwrap();
        fs::write(directory.join("recompression-v1.pending"), b"{interrupted").unwrap();

        let cache = open().unwrap();
        assert_eq!(fs::read(&published).unwrap(), previous);
        assert_eq!(cache.get(&key(1)).as_deref(), Some("previous snapshot"));
        cache.insert(key(2), "new snapshot entry".into(), true);
        drop(cache);

        let cache = open().unwrap();
        assert_eq!(cache.get(&key(1)).as_deref(), Some("previous snapshot"));
        assert_eq!(cache.get(&key(2)).as_deref(), Some("new snapshot entry"));
        drop(cache);
        fs::remove_file(published).unwrap();
        fs::remove_file(directory.join("recompression-v1.lock")).unwrap();
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn recompression_cache_refuses_a_directory_at_the_staging_path() {
        let directory = std::env::temp_dir().join(format!(
            "tokenfold-unit-cache-staging-directory-{}-{}",
            std::process::id(),
            now_ms().unwrap()
        ));
        let open = || RecompressionCache::new(Duration::from_secs(300)).with_disk(&directory);
        let cache = open().unwrap();
        cache.insert(key(1), "previous snapshot".into(), true);
        drop(cache);
        let published = directory.join("recompression-v1.json");
        let previous = fs::read(&published).unwrap();
        let pending = directory.join("recompression-v1.pending");
        fs::create_dir(&pending).unwrap();
        let unrelated = pending.join("unrelated");
        fs::write(&unrelated, b"unrelated bytes").unwrap();

        assert!(open().is_err());
        assert_eq!(fs::read(&published).unwrap(), previous);
        assert_eq!(fs::read(&unrelated).unwrap(), b"unrelated bytes");
        fs::remove_file(unrelated).unwrap();
        fs::remove_dir(pending).unwrap();
        fs::remove_file(published).unwrap();
        fs::remove_file(directory.join("recompression-v1.lock")).unwrap();
        fs::remove_dir(directory).unwrap();
    }
}
