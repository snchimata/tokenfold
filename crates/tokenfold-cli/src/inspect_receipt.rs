//! Read a single proxy receipt without opening the writer, lock or payload store.
use std::path::{Path, PathBuf};

use tokenfold_core::TokenFoldError;
use tokenfold_core::config::proxy::resolve_proxy_args;
use tokenfold_core::private_file;
use tokenfold_core::proxy_receipt::{SUFFIX, read_verified, valid_id};

pub(super) fn run(
    id: &str,
    directory: Option<PathBuf>,
    config: Option<&Path>,
) -> Result<i32, TokenFoldError> {
    if !valid_id(id) {
        return Err(TokenFoldError::InvalidInput(
            "expected a 16-character lowercase hexadecimal receipt ID".into(),
        ));
    }
    let root = if let Some(path) = directory {
        path
    } else {
        let mut argv = vec!["tokenfold-proxy".into()];
        if let Some(file) = config {
            argv.extend(["--config".into(), file.as_os_str().to_owned()]);
        }
        resolve_proxy_args(argv)
            .map_err(|_| TokenFoldError::ConfigError("invalid proxy settings".into()))?
            .args
            .receipts_dir
            .ok_or_else(|| {
                TokenFoldError::ConfigError("set --receipts-dir or configure proxy receipts".into())
            })?
    };
    if !trusted_directory(&root) {
        return Err(TokenFoldError::ConfigError(
            "expected a trusted local receipt directory".into(),
        ));
    }
    let receipt = private_file::open_readonly(&root.join(format!("{id}{SUFFIX}")))
        .and_then(read_verified)
        .ok()
        .filter(|receipt| receipt.request_id == id)
        .ok_or_else(|| {
            TokenFoldError::InternalError("proxy receipt unavailable or invalid".into())
        })?;
    println!("{}", super::json_compact(&receipt)?);
    Ok(0)
}

fn trusted_directory(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if !matches!(path.components().next(), Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
            && path.has_root()
        {
            return false;
        }
    }
    let Ok(meta) = path.symlink_metadata() else {
        return false;
    };
    if !meta.is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.uid() == private_file::effective_uid() && meta.mode() & 0o022 == 0
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
    }
    #[cfg(not(any(unix, windows)))]
    false
}
