use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tokenfold_core::measurement::{MeasurementEvent, opaque_id, parse_event};
use tokenfold_core::transforms::redaction::contains_secret;

use crate::private_file;

pub(crate) const MAX_BYTES: u64 = 4 * 1024 * 1024;

pub(crate) struct AttemptLog {
    path: PathBuf,
    archive: PathBuf,
    lock: File,
    writer: Mutex<Option<Writer>>,
    max_bytes: u64,
}

struct Writer {
    file: File,
    len: u64,
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

impl Writer {
    fn open(path: &Path) -> io::Result<Self> {
        let mut file = private_file::open(path)?;
        let mut len = file.metadata()?.len();
        if len != 0 {
            verify_log(&mut file)?;
            let start = len.saturating_sub(8192);
            file.seek(SeekFrom::Start(start))?;
            let mut tail = vec![0; (len - start) as usize];
            file.read_exact(&mut tail)?;
            if tail.last() != Some(&b'\n') {
                let last = tail
                    .iter()
                    .rposition(|&byte| byte == b'\n')
                    .ok_or(io::ErrorKind::InvalidData)?;
                len = start + last as u64 + 1;
                file.set_len(len)?;
                file.seek(SeekFrom::Start(len))?;
            }
        }
        Ok(Self { file, len })
    }
}

fn verify_log(file: &mut File) -> io::Result<()> {
    if file.metadata()?.len() == 0 {
        return Ok(());
    }
    let mut line = String::new();
    BufReader::new(file.take(8192)).read_line(&mut line)?;
    if !line.ends_with('\n')
        || !parse_event(&line).is_ok_and(|event| {
            event.model.is_none()
                && event.request_id.len() == 16
                && event.request_id.bytes().all(|b| b.is_ascii_hexdigit())
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "existing file is not an attempt log",
        ));
    }
    Ok(())
}

fn verify_archive(path: &Path) -> io::Result<()> {
    match private_file::open_existing(path) {
        Ok(mut file) => verify_log(&mut file),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

impl Drop for AttemptLog {
    fn drop(&mut self) {
        let _ = self.lock.unlock();
    }
}

impl AttemptLog {
    pub(crate) fn open(path: &Path, max_bytes: u64) -> io::Result<Self> {
        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let path = fs::canonicalize(parent)?.join(name);
        let path = match private_file::open_existing(&path) {
            // Resolve an existing Windows short name before deriving its lock and archive.
            Ok(_) => fs::canonicalize(&path)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => path,
            Err(error) => return Err(error),
        };
        let archive = sidecar(&path, ".1");
        let lock = private_file::open(&sidecar(&path, ".lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        verify_archive(&archive)?;
        let writer = Mutex::new(Some(Writer::open(&path)?));
        Ok(Self {
            path,
            archive,
            lock,
            writer,
            max_bytes,
        })
    }

    pub(crate) fn record(&self, proxy_id: &str, event: &MeasurementEvent) {
        let mut safe = event.clone();
        safe.request_id = opaque_id(proxy_id);
        safe.model = None;
        safe.session_id = None;
        safe.agent_label = None;
        safe.project_hash = None;
        safe.blocks = None;
        safe.stable_prefix_sha256 = None;
        safe.prefix_alignment = None;
        safe.auth_kind = None;
        if let Some(estimator) = &mut safe.estimator {
            estimator.model = None;
        }
        let Ok(mut line) = serde_json::to_vec(&safe) else {
            return;
        };
        if contains_secret(&line) {
            return;
        }
        line.push(b'\n');
        if line.len() as u64 > self.max_bytes {
            return;
        }
        let mut writer = self
            .writer
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(active) = writer.as_mut()
            && self.write(active, &line).is_err()
        {
            *writer = None;
            eprintln!("warning: stopped writing the proxy attempt log after a file error");
        }
    }

    fn write(&self, writer: &mut Writer, line: &[u8]) -> io::Result<()> {
        if writer.len.saturating_add(line.len() as u64) > self.max_bytes {
            verify_archive(&self.archive)?;
            fs::rename(&self.path, &self.archive)?;
            *writer = Writer::open(&self.path)?;
        }
        writer.file.write_all(line)?;
        writer.len += line.len() as u64;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tokenfold_core::measurement::{CompletionState, MeasurementSpec, UsageDisposition};

    fn test_paths() -> (PathBuf, PathBuf) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "tokenfold-attempt-log-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let log = root.join("attempts.jsonl");
        (root, log)
    }

    #[test]
    fn attempt_log_rotates_reopens_and_locks_one_private_generation() {
        let (root, path) = test_paths();
        let archive = sidecar(&path, ".1");
        let lock = sidecar(&path, ".lock");
        let log = AttemptLog::open(&path, 600).unwrap();
        assert!(AttemptLog::open(&path, 600).is_err());
        let mut spec = MeasurementSpec::new("fixture");
        for attempt in 1..=4 {
            spec.attempt = attempt;
            log.record(
                "proxy-id",
                &spec.finish(CompletionState::Completed, None, UsageDisposition::Absent),
            );
        }
        let check = |path: &Path, attempt| {
            let body = fs::read_to_string(path).unwrap();
            assert!(body.len() <= 600);
            assert_eq!(body.lines().count(), 1);
            assert_eq!(parse_event(&body).unwrap().attempt, attempt);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(
                    fs::metadata(path).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
        };
        check(&path, 4);
        check(&archive, 3);
        drop(log);
        let reopened = AttemptLog::open(&path, 600).unwrap();
        spec.attempt = 5;
        reopened.record(
            "proxy-id",
            &spec.finish(CompletionState::Completed, None, UsageDisposition::Absent),
        );
        check(&path, 5);
        check(&archive, 4);
        drop(reopened);
        for file in [path, archive, lock] {
            fs::remove_file(file).unwrap();
        }
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn attempt_log_refuses_preexisting_non_log_content_without_modifying_it() {
        let (root, path) = test_paths();
        let mut file = private_file::open(&path).unwrap();
        file.write_all(b"unrelated content").unwrap();
        drop(file);
        assert!(AttemptLog::open(&path, 600).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"unrelated content");
        fs::remove_file(sidecar(&path, ".lock")).unwrap();
        fs::remove_file(path).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn attempt_log_repairs_torn_tail_but_refuses_foreign_archive() {
        let (root, path) = test_paths();
        let archive = sidecar(&path, ".1");
        let log = AttemptLog::open(&path, 4096).unwrap();
        let event = MeasurementSpec::new("fixture").finish(
            CompletionState::Completed,
            None,
            UsageDisposition::Absent,
        );
        log.record("one", &event);
        drop(log);
        let mut file = private_file::open_existing(&path).unwrap();
        file.seek(SeekFrom::End(0)).unwrap();
        file.write_all(b"{partial").unwrap();
        drop(file);
        let reopened = AttemptLog::open(&path, 4096).unwrap();
        reopened.record("two", &event);
        drop(reopened);
        let body = fs::read_to_string(&path).unwrap();
        assert_eq!(body.lines().count(), 2);
        assert!(body.lines().all(|line| parse_event(line).is_ok()));
        let mut foreign = private_file::open(&archive).unwrap();
        foreign.write_all(b"unrelated archive").unwrap();
        drop(foreign);
        assert!(AttemptLog::open(&path, 4096).is_err());
        assert_eq!(fs::read(&archive).unwrap(), b"unrelated archive");
        for file in [sidecar(&path, ".lock"), archive, path] {
            fs::remove_file(file).unwrap();
        }
        fs::remove_dir(root).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn attempt_log_refuses_extended_macos_acl_even_with_owner_only_mode() {
        let (root, path) = test_paths();
        drop(private_file::open(&path).unwrap());
        assert!(
            std::process::Command::new("chmod")
                .args(["+a", "everyone allow read"])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        assert!(private_file::open_existing(&path).is_err());
        fs::remove_file(path).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn attempt_log_refuses_hard_linked_files() {
        let (root, primary) = test_paths();
        drop(private_file::open(&primary).unwrap());
        let alias = root.join("alias");
        fs::hard_link(&primary, &alias).unwrap();
        assert!(private_file::open(&primary).is_err());
        assert!(private_file::open(&alias).is_err());
        fs::remove_file(alias).unwrap();
        fs::remove_file(primary).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
