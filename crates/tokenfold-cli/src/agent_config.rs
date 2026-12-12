mod jsonc;

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tokenfold_core::{TokenFoldError, paths::data_dir, retrieval_store::hex_sha256};

use self::jsonc::Config;

const MANAGED: &[u8] = br#"{"command":"tokenfold","args":["mcp","serve"],"env":{}}"#;
const MAX_FILE: u64 = 4 * 1024 * 1024;

fn config_error(message: &str) -> TokenFoldError {
    TokenFoldError::ConfigError(message.into())
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", content = "sha256", rename_all = "snake_case")]
enum Original {
    Absent,
    Present(String),
}

impl Original {
    fn matches(&self, bytes: Option<&[u8]>) -> bool {
        match (self, bytes) {
            (Self::Absent, None) => true,
            (Self::Present(expected), Some(bytes)) => *expected == hex_sha256(bytes),
            _ => false,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u8,
    original: Original,
    installed: String,
}

struct State {
    dir: PathBuf,
    manifest: PathBuf,
    backup: PathBuf,
    stage: PathBuf,
}

impl State {
    fn for_path(path: &Path) -> Result<Self, TokenFoldError> {
        let root = data_dir();
        if !root.is_absolute() {
            return Err(config_error(
                "agent config requires an absolute Tokenfold data root",
            ));
        }
        let canonical = fs::canonicalize(
            path.parent()
                .ok_or_else(|| config_error("agent config requires a project directory"))?,
        )?
        .join(
            path.file_name()
                .ok_or_else(|| config_error("missing agent config filename"))?,
        );
        let key = hex_sha256(canonical.as_os_str().as_encoded_bytes());
        let dir = root.join("agent-config").join(key);
        Ok(Self {
            manifest: dir.join("install.json"),
            backup: dir.join("original"),
            stage: path.with_file_name(".mcp.json.tokenfold-stage"),
            dir,
        })
    }

    fn lock(&self) -> Result<File, TokenFoldError> {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&self.dir)?;
        self.check_directory(false)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.lock_path()?)?;
        lock.try_lock()
            .map_err(|_| config_error("agent configuration is locked by another operation"))?;
        Ok(lock)
    }

    fn lock_path(&self) -> Result<PathBuf, TokenFoldError> {
        let lock = self.dir.join("lock");
        regular(&lock)?;
        Ok(lock)
    }

    fn check_directory(&self, allow_missing: bool) -> Result<(), TokenFoldError> {
        match fs::symlink_metadata(&self.dir) {
            Ok(metadata) if metadata.file_type().is_dir() => Ok(()),
            Ok(_) => Err(config_error(
                "expected a regular agent configuration state directory",
            )),
            Err(error) if allow_missing && error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    fn read_manifest(&self) -> Result<Option<Manifest>, TokenFoldError> {
        read(&self.manifest)?
            .map(|bytes| {
                let manifest: Manifest = serde_json::from_slice(&bytes)
                    .map_err(|_| config_error("invalid agent installation manifest"))?;
                if manifest.version != 1 {
                    return Err(config_error(
                        "unsupported agent installation manifest version",
                    ));
                }
                Ok(manifest)
            })
            .transpose()
    }

    fn finish(&self) -> Result<(), TokenFoldError> {
        // Keep the journal until the backup and any target staging file are gone.
        discard(&self.stage)?;
        discard(&self.backup)?;
        discard(&self.backup.with_extension("stage"))?;
        discard(&self.manifest)
    }
}

pub(super) fn is_configured(path: &Path) -> Result<bool, TokenFoldError> {
    let bytes = read(path)?;
    Ok(bytes
        .as_deref()
        .map(Config::parse)
        .transpose()?
        .is_some_and(|doc| doc.entry.is_some()))
}

pub(super) fn install(path: &Path, dry_run: bool) -> Result<bool, TokenFoldError> {
    let state = State::for_path(path)?;
    let _lock = if dry_run {
        // The preview is a read-only snapshot, not a guarantee that a later install can lock or write.
        state.check_directory(true)?;
        state.lock_path()?;
        None
    } else {
        Some(state.lock()?)
    };
    let current = read(path)?;
    let journal = state.read_manifest()?;
    let Some(installed) = candidate(current.as_deref())? else {
        if let Some(manifest) = journal
            && current
                .as_deref()
                .is_some_and(|bytes| hex_sha256(bytes) == manifest.installed)
        {
            // A crash between linking a fresh config and unlinking its stage leaves both names.
            if dry_run {
                regular(&state.stage)?;
            } else {
                discard(&state.stage)?;
            }
        }
        return Ok(false);
    };
    let installed_hash = hex_sha256(&installed);
    let staged = regular(&state.stage)?;
    let new_manifest = match journal {
        Some(manifest) => {
            if !manifest.original.matches(current.as_deref())
                || manifest.installed != installed_hash
            {
                return Err(config_error(
                    "owned MCP config changed; run uninit before installing again",
                ));
            }
            None
        }
        None => {
            if staged || regular(&state.backup)? {
                return Err(config_error(
                    "unrecognized MCP transaction files; no settings changed",
                ));
            }
            regular(&state.manifest.with_extension("stage"))?;
            Some(Manifest {
                version: 1,
                original: current.as_deref().map_or(Original::Absent, |bytes| {
                    Original::Present(hex_sha256(bytes))
                }),
                installed: installed_hash,
            })
        }
    };
    let backup = if let Some(original) = &current {
        match read(&state.backup)? {
            Some(existing) if existing != *original => {
                return Err(config_error("MCP backup does not match the original"));
            }
            Some(_) => None,
            None => {
                regular(&state.backup.with_extension("stage"))?;
                Some(original)
            }
        }
    } else if regular(&state.backup)? {
        return Err(config_error("MCP backup does not match the original"));
    } else {
        None
    };
    if dry_run {
        return Ok(true);
    }
    if let Some(manifest) = new_manifest {
        let journal = serde_json::to_vec(&manifest)
            .map_err(|_| config_error("could not encode MCP installation manifest"))?;
        publish(
            &state.manifest,
            &state.manifest.with_extension("stage"),
            None,
            &journal,
            None,
        )?;
    }
    if let Some(original) = backup {
        publish(
            &state.backup,
            &state.backup.with_extension("stage"),
            None,
            original,
            Some(path),
        )?;
    }
    publish(path, &state.stage, current.as_deref(), &installed, None)?;
    Ok(true)
}

pub(super) fn uninstall(path: &Path) -> Result<bool, TokenFoldError> {
    let state = State::for_path(path)?;
    let _lock = state.lock()?;
    let current = read(path)?;
    let Some(manifest) = state.read_manifest()? else {
        if current
            .as_deref()
            .map(Config::parse)
            .transpose()?
            .is_some_and(|doc| doc.entry.is_some())
        {
            return Err(config_error(
                "MCP entry has no Tokenfold ownership manifest; not removing it",
            ));
        }
        return Ok(false);
    };
    let backup = read(&state.backup)?;
    if backup.is_some() && !manifest.original.matches(backup.as_deref()) {
        return Err(config_error("MCP backup does not match the original"));
    }
    if manifest.original.matches(current.as_deref()) {
        state.finish()?;
        return Ok(false);
    }
    let Some(bytes) = current.as_deref() else {
        return Err(config_error(
            "installed MCP config is missing; keeping recovery files",
        ));
    };
    if hex_sha256(bytes) == manifest.installed {
        match (&manifest.original, &backup) {
            (Original::Absent, _) => {
                unchanged(path, Some(bytes))?;
                fs::remove_file(path)?;
            }
            (Original::Present(_), Some(original)) => {
                publish(path, &state.stage, Some(bytes), original, None)?
            }
            _ => {
                return Err(config_error(
                    "original MCP backup is missing; not changing the file",
                ));
            }
        }
    } else {
        let doc = Config::parse(bytes)?;
        if doc.entry.is_none() {
            state.finish()?;
            return Ok(false);
        }
        if !doc.exact_entry() {
            return Err(config_error("owned MCP entry was edited; not removing it"));
        }
        if matches!(manifest.original, Original::Present(_)) && backup.is_none() {
            return Err(config_error(
                "original MCP backup is missing; not changing the file",
            ));
        }
        let updated = doc.removed().expect("an unchanged owned entry exists");
        Config::parse(&updated)?;
        publish(path, &state.stage, Some(bytes), &updated, None)?;
    }
    state.finish()?;
    Ok(true)
}

fn candidate(current: Option<&[u8]>) -> Result<Option<Vec<u8>>, TokenFoldError> {
    let config = Config::parse(current.unwrap_or(b"{}"))?;
    if config.entry.is_some() {
        if config.exact_entry() {
            return Ok(None);
        }
        return Err(config_error(
            "an existing MCP tokenfold entry is not the installed value; not replacing it",
        ));
    }
    let installed = config.installed();
    if installed.len() as u64 > MAX_FILE {
        return Err(config_error(
            "installed MCP config would exceed the size limit",
        ));
    }
    Config::parse(&installed)?;
    Ok(Some(installed))
}

fn regular(path: &Path) -> Result<bool, TokenFoldError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(true),
        Ok(_) => Err(config_error(
            "agent config and transaction sidecars must be regular files",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn discard(path: &Path) -> Result<(), TokenFoldError> {
    if regular(path)? {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn read(path: &Path) -> Result<Option<Vec<u8>>, TokenFoldError> {
    if !regular(path)? {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_FILE + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(config_error(
            "MCP config or transaction file exceeds the size limit",
        ));
    }
    Ok(Some(bytes))
}

fn unchanged(path: &Path, expected: Option<&[u8]>) -> Result<(), TokenFoldError> {
    if read(path)?.as_deref() != expected {
        return Err(config_error(
            "MCP config changed during the transaction; not overwriting it",
        ));
    }
    Ok(())
}

fn publish(
    path: &Path,
    stage: &Path,
    expected: Option<&[u8]>,
    bytes: &[u8],
    backup_source: Option<&Path>,
) -> Result<(), TokenFoldError> {
    unchanged(path, expected)?;
    if let Some(source) = backup_source {
        unchanged(source, Some(bytes))?;
    }
    discard(stage)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(stage)?;
    let staged = (|| {
        #[cfg(windows)]
        if let Some(source) = backup_source.or(expected.map(|_| path)) {
            tokenfold_core::stats::copy_file_security(source, stage)?;
        }
        file.write_all(bytes)?;
        if expected.is_some() && backup_source.is_none() {
            let metadata = fs::metadata(path)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::{MetadataExt, PermissionsExt};
                let staged = file.metadata()?;
                if staged.uid() != metadata.uid()
                    || staged.gid() != metadata.gid() && metadata.mode() & 0o070 != 0
                {
                    return Err(config_error(
                        "MCP config replacement would change file ownership",
                    ));
                }
                file.set_permissions(fs::Permissions::from_mode(metadata.mode() & 0o777))?;
            }
            #[cfg(not(unix))]
            file.set_permissions(metadata.permissions())?;
        }
        file.sync_all()?;
        Ok::<_, TokenFoldError>(())
    })();
    drop(file);
    let result = staged.and_then(|()| {
        unchanged(path, expected)?;
        if let Some(source) = backup_source {
            unchanged(source, Some(bytes))?;
        }
        if expected.is_some() {
            fs::rename(stage, path)?;
        } else {
            // Publishing a newly created config or state file must not clobber another creator.
            fs::hard_link(stage, path)?;
            fs::remove_file(stage)?;
        }
        Ok(())
    });
    if result.is_err() {
        let _ = fs::remove_file(stage);
    }
    result
}
