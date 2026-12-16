use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

use super::{
    DEFAULT_TTL_SECONDS, RetrievalStore, STORE_LOCK, TEMP_COUNTER, hex_sha256, lock_store,
    publish_file, write_stage,
};
use crate::errors::TokenFoldError;
use crate::transforms::redaction::contains_storage_secret;

pub(crate) const MAX_VALUE_BYTES: usize = 1024 * 1024;
const MAX_ENTRIES: usize = 128;
const BUCKET: &str = ".handoff-v1";
const EXTENSION: &str = "tfh";
const PENDING: &str = ".pending";

#[derive(Debug)]
pub(crate) enum Error {
    BadOption,
    Secret,
    Full,
    Missing,
    Expired,
    Unavailable,
}

impl From<io::Error> for Error {
    fn from(_: io::Error) -> Self {
        Self::Unavailable
    }
}

impl From<TokenFoldError> for Error {
    fn from(_: TokenFoldError) -> Self {
        Self::Unavailable
    }
}

pub(crate) struct Handoff<'a> {
    root: &'a Path,
    dir: PathBuf,
}

impl<'a> Handoff<'a> {
    pub(crate) fn new(store: &'a RetrievalStore, namespace: &str) -> Result<Self, Error> {
        let RetrievalStore::Filesystem { root } = store else {
            return Err(Error::Unavailable);
        };
        Ok(Self {
            root,
            dir: root.join(BUCKET).join(hex_sha256(namespace.as_bytes())),
        })
    }

    pub(crate) fn save(
        &self,
        key: Option<String>,
        value: &[u8],
        ttl: Option<u64>,
    ) -> Result<String, Error> {
        if let Some(key) = &key {
            validate_key(key)?;
        }
        if contains_storage_secret(value) {
            return Err(Error::Secret);
        }
        let ttl = ttl.unwrap_or(DEFAULT_TTL_SECONDS);
        if !(1..=DEFAULT_TTL_SECONDS).contains(&ttl) {
            return Err(Error::BadOption);
        }
        let _lock = lock_store(self.root)?;
        private_dir(&self.root.join(BUCKET))?;
        private_dir(&self.dir)?;
        let now = now_millis();
        let records = self.records()?;
        let key = match key {
            Some(key) => key,
            None => loop {
                let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
                let stamp = format!("{}-{now}-{id}", std::process::id());
                let key = hex_sha256(stamp.as_bytes())[..32].to_owned();
                if !records.iter().any(|record| record.key == key) {
                    break key;
                }
            },
        };
        let reclaim =
            if !records.iter().any(|record| record.key == key) && records.len() >= MAX_ENTRIES {
                let expired = records
                    .iter()
                    .filter(|record| record.expires <= now)
                    .min_by_key(|record| record.expires)
                    .ok_or(Error::Full)?;
                Some(self.path(&expired.key))
            } else {
                None
            };
        let mut bytes = format!("{} {key}\n", now.saturating_add(ttl * 1000)).into_bytes();
        bytes.extend_from_slice(value);
        // One fixed staging name under the lock bounds abandoned writes after a crash.
        let pending = self.dir.join(PENDING);
        remove_file(&pending)?;
        let options = OpenOptions::new();
        #[cfg(unix)]
        let options = {
            use std::os::unix::fs::OpenOptionsExt;
            let mut options = options;
            options.mode(0o600);
            options
        };
        write_stage(&pending, &bytes, options)?;
        if let Some(expired) = reclaim
            && let Err(error) = remove_file(&expired)
        {
            let _ = remove_file(&pending);
            return Err(error);
        }
        publish_file(&pending, &self.path(&key))?;
        Ok(key)
    }

    pub(crate) fn load(&self, key: &str) -> Result<Vec<u8>, Error> {
        validate_key(key)?;
        let _lock = self.existing_lock(false)?.ok_or(Error::Missing)?;
        let (record, input) = open_record(&self.path(key))?.ok_or(Error::Missing)?;
        if record.key != key {
            return Err(Error::Unavailable);
        }
        if record.expires <= now_millis() {
            return Err(Error::Expired);
        }
        let mut bytes = Vec::new();
        input
            .take((MAX_VALUE_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_VALUE_BYTES {
            return Err(Error::Unavailable);
        }
        Ok(bytes)
    }

    pub(crate) fn keys(&self) -> Result<Vec<String>, Error> {
        let Some(_lock) = self.existing_lock(false)? else {
            return Ok(Vec::new());
        };
        let now = now_millis();
        let mut keys: Vec<_> = self
            .records()?
            .into_iter()
            .filter(|record| record.expires > now)
            .map(|record| record.key)
            .collect();
        keys.sort_unstable();
        Ok(keys)
    }

    pub(crate) fn delete(&self, key: &str) -> Result<bool, Error> {
        validate_key(key)?;
        let Some(_lock) = self.existing_lock(true)? else {
            return Ok(false);
        };
        remove_file(&self.dir.join(PENDING))?;
        remove_file(&self.path(key))
    }

    fn path(&self, key: &str) -> PathBuf {
        self.dir
            .join(hex_sha256(key.as_bytes()))
            .with_extension(EXTENSION)
    }

    fn existing_lock(&self, exclusive: bool) -> Result<Option<File>, Error> {
        let Some(lock) = optional(
            OpenOptions::new()
                .read(true)
                .write(exclusive)
                .open(self.root.join(STORE_LOCK)),
        )?
        else {
            return Ok(None);
        };
        if exclusive {
            lock.lock()?;
        } else {
            lock.lock_shared()?;
        }
        Ok((is_dir(&self.root.join(BUCKET))? && is_dir(&self.dir)?).then_some(lock))
    }

    fn records(&self) -> Result<Vec<Record>, Error> {
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == EXTENSION) {
                let (record, _) = open_record(&path)?.ok_or(Error::Unavailable)?;
                if self.path(&record.key) != path {
                    return Err(Error::Unavailable);
                }
                out.push(record);
            }
        }
        Ok(out)
    }
}

struct Record {
    key: String,
    expires: u64,
}

fn open_record(path: &Path) -> Result<Option<(Record, BufReader<File>)>, Error> {
    let Some(meta) = optional(fs::symlink_metadata(path))? else {
        return Ok(None);
    };
    if !meta.is_file() {
        return Err(Error::Unavailable);
    }
    let mut input = BufReader::with_capacity(96, File::open(path)?);
    let mut header = String::new();
    // Read only the bounded header when enumerating keys or checking quota.
    input.by_ref().take(96).read_line(&mut header)?;
    let (expires, key) = header
        .strip_suffix('\n')
        .and_then(|line| line.split_once(' '))
        .ok_or(Error::Unavailable)?;
    validate_key(key).map_err(|_| Error::Unavailable)?;
    let record = Record {
        key: key.to_owned(),
        expires: expires.parse().map_err(|_| Error::Unavailable)?,
    };
    Ok(Some((record, input)))
}

fn validate_key(key: &str) -> Result<(), Error> {
    if contains_storage_secret(key.as_bytes()) {
        return Err(Error::Secret);
    }
    if key.is_empty()
        || key.len() > 64
        || !key
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return Err(Error::BadOption);
    }
    Ok(())
}

fn optional<T>(result: io::Result<T>) -> Result<Option<T>, Error> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn is_dir(path: &Path) -> Result<bool, Error> {
    match optional(fs::symlink_metadata(path))? {
        None => Ok(false),
        Some(meta) if meta.is_dir() => Ok(true),
        Some(_) => Err(Error::Unavailable),
    }
}

fn private_dir(path: &Path) -> Result<(), Error> {
    if !is_dir(path)? {
        let builder = DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = builder;
            builder.mode(0o700);
            builder
        };
        builder.create(path)?;
    }
    Ok(())
}

fn remove_file(path: &Path) -> Result<bool, Error> {
    Ok(optional(fs::remove_file(path))?.is_some())
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}
