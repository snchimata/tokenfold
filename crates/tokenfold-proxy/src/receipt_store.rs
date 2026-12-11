//! Opt-in, metadata-only history; never send request or response bytes into this module.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tokenfold_core::Fidelity;
use tokenfold_core::report::{BudgetStatus, CompressionReport};
use tokenfold_core::status::Status;
use tokenfold_core::transforms::redaction::contains_secret;

use crate::private_file;

pub(crate) const LIMIT: usize = 256;
const MAX_RECEIPT_BYTES: u64 = 4096;
const LOCK: &str = ".tokenfold-receipts.lock";
const STAGING: &str = ".tokenfold-receipt.pending";
const SUFFIX: &str = ".receipt.json";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Surface {
    Local,
    Provider,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    TokenfoldProxyReceipt,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReceiptBudget {
    status: BudgetStatus,
    target_tokens: Option<usize>,
    protected_floor: usize,
    achieved_tokens: usize,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Receipt {
    kind: Kind,
    schema_version: u8,
    pub(crate) request_id: String,
    surface: Surface,
    status: Status,
    fidelity: Option<Fidelity>,
    original_tokens: usize,
    compressed_tokens: usize,
    saved_tokens: usize,
    estimator_is_exact: bool,
    budget: Option<ReceiptBudget>,
    modified_units: Option<usize>,
    retrieval_markers: usize,
    redacted: bool,
    // Old version-1 receipts must still serialize to their original bytes for retention.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    feature_digest: Option<String>,
}

impl Receipt {
    pub(crate) fn from_report(id: String, local: bool, report: &CompressionReport) -> Option<Self> {
        let feature_digest = report.feature_digest.clone()?;
        Some(Self {
            kind: Kind::TokenfoldProxyReceipt,
            schema_version: 1,
            request_id: id,
            surface: if local {
                Surface::Local
            } else {
                Surface::Provider
            },
            status: report.status.clone(),
            fidelity: report.fidelity,
            original_tokens: report.original_tokens,
            compressed_tokens: report.compressed_tokens,
            saved_tokens: report.saved_tokens,
            estimator_is_exact: report.estimator.is_exact,
            budget: report.budget.as_ref().map(|budget| ReceiptBudget {
                status: budget.status,
                target_tokens: budget.target_tokens,
                protected_floor: budget.protected_floor,
                achieved_tokens: budget.achieved_tokens,
            }),
            modified_units: (!report.units.is_empty()).then(|| {
                report
                    .units
                    .iter()
                    .filter(|unit| unit.sha256_before != unit.sha256_after)
                    .count()
            }),
            retrieval_markers: report
                .retrieval
                .as_ref()
                .map_or(0, |retrieval| retrieval.marker_count),
            redacted: report.redaction_applied(),
            feature_digest: Some(feature_digest),
        })
    }

    pub(crate) fn observation(
        id: String,
        original: usize,
        compressed: usize,
        redacted: bool,
        feature_digest: String,
    ) -> Self {
        Self {
            kind: Kind::TokenfoldProxyReceipt,
            schema_version: 1,
            request_id: id,
            surface: Surface::Provider,
            status: Status::Compressed,
            fidelity: Some(Fidelity::Lossless),
            original_tokens: original,
            compressed_tokens: compressed,
            saved_tokens: original.saturating_sub(compressed),
            estimator_is_exact: false,
            budget: None,
            modified_units: None,
            retrieval_markers: 0,
            redacted,
            feature_digest: Some(feature_digest),
        }
    }
}

pub(crate) struct ReceiptStore {
    root: PathBuf,
    lock: File,
    files: Mutex<Option<VecDeque<PathBuf>>>,
    limit: usize,
}

impl Drop for ReceiptStore {
    fn drop(&mut self) {
        let _ = self.lock.unlock();
    }
}

fn managed_id(path: &Path) -> Option<&str> {
    let id = path.file_name()?.to_str()?.strip_suffix(SUFFIX)?;
    valid_id(id).then_some(id)
}

fn valid_id(id: &str) -> bool {
    valid_hex(id, 16)
}

fn valid_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn read_verified(file: File) -> io::Result<Receipt> {
    let mut bytes = Vec::new();
    file.take(MAX_RECEIPT_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 <= MAX_RECEIPT_BYTES
        && let Ok(receipt) = serde_json::from_slice::<Receipt>(&bytes)
        && receipt.schema_version == 1
        && valid_id(&receipt.request_id)
        && receipt
            .feature_digest
            .as_deref()
            .is_none_or(|digest| valid_hex(digest, 64))
        && serde_json::to_vec(&receipt)? == bytes
    {
        return Ok(receipt);
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "unrecognized receipt",
    ))
}

fn verify(path: &Path) -> io::Result<std::time::SystemTime> {
    let file = private_file::open_existing(path)?;
    let modified = file.metadata()?.modified()?;
    if Some(read_verified(file)?.request_id.as_str()) != managed_id(path) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(modified)
}

impl ReceiptStore {
    pub(crate) fn open(root: &Path, limit: usize) -> io::Result<Self> {
        let root = fs::canonicalize(root)?;
        let lock = private_file::open(&root.join(LOCK))?;
        lock.try_lock().map_err(io::Error::from)?;
        let mut existing = Vec::new();
        for (index, entry) in fs::read_dir(&root)?.enumerate() {
            if index >= 4096 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let path = entry?.path();
            if managed_id(&path).is_some() {
                existing.push((verify(&path)?, path));
                if existing.len() > limit.saturating_add(1) {
                    return Err(io::ErrorKind::InvalidData.into());
                }
            }
        }
        existing.sort_unstable();
        let pending = root.join(STAGING);
        match private_file::open_existing(&pending) {
            Ok(file) => {
                read_verified(file)?;
                fs::remove_file(&pending)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
        let mut queue: VecDeque<_> = existing.into_iter().map(|(_, path)| path).collect();
        if queue.len() > limit {
            remove_oldest(&mut queue)?;
        }
        let files = Mutex::new(Some(queue));
        Ok(Self {
            root,
            lock,
            files,
            limit,
        })
    }

    pub(crate) fn record(&self, receipt: &Receipt) {
        let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(paths) = files.as_mut()
            && self.publish(paths, receipt).is_err()
        {
            *files = None;
            eprintln!("warning: stopped writing private proxy receipts after a file error");
        }
    }

    fn publish(&self, files: &mut VecDeque<PathBuf>, receipt: &Receipt) -> io::Result<()> {
        let target = self.root.join(format!("{}{SUFFIX}", receipt.request_id));
        if managed_id(&target) != Some(receipt.request_id.as_str())
            || !receipt
                .feature_digest
                .as_deref()
                .is_some_and(|digest| valid_hex(digest, 64))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        match fs::symlink_metadata(&target) {
            Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
        let bytes = serde_json::to_vec(receipt)?;
        if bytes.len() as u64 > MAX_RECEIPT_BYTES || contains_secret(&bytes) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let pending = self.root.join(STAGING);
        let mut file = private_file::create_new(&pending)?;
        let written = file.write_all(&bytes);
        drop(file);
        let result = written.and_then(|()| {
            private_file::publish_new(&pending, &target)?;
            files.push_back(target);
            if files.len() > self.limit {
                remove_oldest(files)?;
            }
            Ok(())
        });
        if result.is_err() {
            let _ = fs::remove_file(&pending);
        }
        result
    }
}

fn remove_oldest(files: &mut VecDeque<PathBuf>) -> io::Result<()> {
    let oldest = files.front().ok_or(io::ErrorKind::InvalidInput)?;
    verify(oldest)?;
    fs::remove_file(oldest)?;
    files.pop_front();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipt_retention_reopens_and_only_removes_managed_files() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("tokenfold-receipts-{}-{nonce}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let unrelated = root.join("keep.txt");
        fs::write(&unrelated, b"untouched").unwrap();
        let path_for = |seq: u32| root.join(format!("{seq:016x}{SUFFIX}"));
        let observation =
            |seq: u32| Receipt::observation(format!("{seq:016x}"), 20, 10, false, "ab".repeat(32));
        let record = |store: &ReceiptStore, seq: u32| store.record(&observation(seq));
        let legacy = concat!(
            r#"{"kind":"tokenfold_proxy_receipt","schema_version":1,"request_id":"0000000000000001","surface":"provider","status":"compressed","fidelity":"lossless","#,
            r#""original_tokens":20,"compressed_tokens":10,"saved_tokens":10,"estimator_is_exact":false,"budget":null,"modified_units":null,"retrieval_markers":0,"redacted":false}"#,
        );
        private_file::create_new(&path_for(1))
            .unwrap()
            .write_all(legacy.as_bytes())
            .unwrap();
        let store = ReceiptStore::open(&root, 2).unwrap();
        assert!(ReceiptStore::open(&root, 2).is_err());
        assert_eq!(fs::read(path_for(1)).unwrap(), legacy.as_bytes());
        for seq in 2..=3 {
            record(&store, seq);
        }
        assert!(!path_for(1).exists());
        assert!(verify(&path_for(2)).is_ok() && verify(&path_for(3)).is_ok());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(path_for(3)).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        drop(store);
        let mut partial = private_file::create_new(&root.join(STAGING)).unwrap();
        partial.write_all(b"{partial").unwrap();
        drop(partial);
        assert!(ReceiptStore::open(&root, 2).is_err());
        assert_eq!(fs::read(root.join(STAGING)).unwrap(), b"{partial");
        fs::remove_file(root.join(STAGING)).unwrap();
        let mut malformed = observation(4);
        malformed.feature_digest = Some("not-a-digest".into());
        private_file::create_new(&root.join(STAGING))
            .unwrap()
            .write_all(&serde_json::to_vec(&malformed).unwrap())
            .unwrap();
        assert!(ReceiptStore::open(&root, 2).is_err());
        assert!(root.join(STAGING).exists());
        fs::remove_file(root.join(STAGING)).unwrap();
        let mut known = private_file::create_new(&root.join(STAGING)).unwrap();
        known.write_all(legacy.as_bytes()).unwrap();
        drop(known);
        let original = fs::read(path_for(3)).unwrap();
        assert!(private_file::publish_new(&root.join(STAGING), &path_for(3)).is_err());
        assert_eq!(fs::read(path_for(3)).unwrap(), original);
        let reopened = ReceiptStore::open(&root, 2).unwrap();
        assert!(!root.join(STAGING).exists());
        record(&reopened, 4);
        assert!(!path_for(2).exists());
        assert!(verify(&path_for(3)).is_ok() && verify(&path_for(4)).is_ok());
        assert_eq!(fs::read(&unrelated).unwrap(), b"untouched");
        let collision = reopened.publish(
            &mut VecDeque::from([path_for(3), path_for(4)]),
            &observation(4),
        );
        assert!(matches!(collision, Err(ref err) if err.kind() == io::ErrorKind::AlreadyExists));
        assert!(verify(&path_for(3)).is_ok());
        assert_eq!(
            read_verified(private_file::open_existing(&path_for(4)).unwrap())
                .unwrap()
                .original_tokens,
            20
        );
        drop(reopened);
        for path in [path_for(3), path_for(4), unrelated, root.join(LOCK)] {
            fs::remove_file(path).unwrap();
        }
        fs::remove_dir(root).unwrap();
    }
}
