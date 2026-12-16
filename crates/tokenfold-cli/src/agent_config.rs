mod codex;
mod hosts;
mod jsonc;
pub(super) use hosts::{HOSTS, detected, host};
mod project;

pub(crate) use project::ProjectRoute;

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tokenfold_core::{TokenFoldError, paths::data_dir, retrieval_store::hex_sha256};

use self::jsonc::Config;

const MANAGED: &[u8] = br#"{"command":"tokenfold","args":["mcp","serve"],"env":{}}"#;
const MAX_FILE: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Companion {
    Serena,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Integration<'a> {
    VscodeClaude {
        one_million: bool,
        tool_search: Option<&'a str>,
    },
    Mcp(Option<Companion>),
    Host(&'static hosts::Host),
    ClaudeOutputHook,
    OpenCodeRoute,
    OmpRoute,
    Codex {
        mcp: bool,
        route: bool,
        hook: bool,
        companion: Option<Companion>,
    },
}

impl Integration<'_> {
    pub(super) const VSCODE: Self = Self::VscodeClaude {
        one_million: false,
        tool_search: None,
    };
    fn vscode(self) -> bool {
        matches!(self, Self::VscodeClaude { .. })
    }

    pub(super) fn path(self, project: &Path) -> PathBuf {
        match self {
            Self::Codex { .. } => project.join(".codex").join("config.toml"),
            Self::Mcp(_) => project.join(".mcp.json"),
            Self::Host(host) => project.join(host.path),
            Self::OmpRoute => project.join("omp").join("models.yml"),
            Self::OpenCodeRoute => project.join(".opencode").join("tokenfold.json"),
            Self::VscodeClaude { .. } | Self::ClaudeOutputHook => {
                project.join(".claude").join("settings.local.json")
            }
        }
    }

    pub(super) const CODEX: Self = Self::Codex {
        mcp: false,
        route: false,
        hook: false,
        companion: None,
    };

    fn companion(self) -> Option<Companion> {
        match self {
            Self::Mcp(value)
            | Self::Codex {
                companion: value, ..
            } => value,
            _ => None,
        }
    }

    fn installed(self, path: &Path, bytes: &[u8], expected: &str) -> bool {
        hex_sha256(bytes) == expected
            || matches!(self, Self::Codex { .. }) && codex::approved_install(path, bytes, expected)
    }

    fn whole_file(self) -> bool {
        !matches!(self, Self::Mcp(_))
    }

    fn settings(self, current: Option<&[u8]>) -> Result<Vec<u8>, TokenFoldError> {
        let executable = std::env::current_exe()?;
        let bytes = if let Self::Host(host) = self {
            host.insert(current, &executable)?
        } else if let Self::Codex {
            mcp,
            route,
            hook,
            companion,
        } = self
        {
            codex::insert(
                current.unwrap_or_default(),
                &executable,
                mcp,
                route,
                hook,
                companion.is_some(),
            )?
        } else if let Self::VscodeClaude {
            one_million,
            tool_search,
        } = self
        {
            jsonc::insert_claude_env(
                current.unwrap_or(b"{}"),
                "http://127.0.0.1:8787",
                one_million,
                tool_search,
            )?
        } else if self == Self::ClaudeOutputHook {
            let command = executable
                .to_str()
                .filter(|command| executable.is_absolute() && !command.contains("${"))
                .ok_or_else(|| {
                    config_error("Claude hook requires a plain absolute executable path")
                })?;
            jsonc::insert_hook(current.unwrap_or(b"{}"), command)?
        } else {
            return Err(config_error("unsupported persistent settings integration"));
        };
        if bytes.len() as u64 > MAX_FILE {
            return Err(config_error(
                "installed agent settings would exceed the size limit",
            ));
        }
        Ok(bytes)
    }
}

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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    vscode_claude: bool,
    version: u8,
    original: Original,
    installed: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    companion_mcp: Option<Companion>,
}

struct State {
    dir: PathBuf,
    manifest: PathBuf,
    backup: PathBuf,
    stage: PathBuf,
}

struct ConfigLock(File);

impl Drop for ConfigLock {
    fn drop(&mut self) {
        // A concurrent fork can retain the descriptor until exec, even with CLOEXEC.
        let _ = self.0.unlock();
    }
}

impl State {
    fn for_path(path: &Path, integration: Integration) -> Result<Self, TokenFoldError> {
        let root = data_dir();
        if !root.is_absolute() {
            return Err(config_error(
                "agent config requires an absolute Tokenfold data root",
            ));
        }
        let project = path
            .parent()
            .and_then(|parent| {
                if integration.whole_file() {
                    parent.parent()
                } else {
                    Some(parent)
                }
            })
            .ok_or_else(|| config_error("agent config requires a project directory"))?;
        let canonical =
            fs::canonicalize(project)?.join(path.strip_prefix(project).expect("ancestor"));
        let key = hex_sha256(canonical.as_os_str().as_encoded_bytes());
        let dir = root.join("agent-config").join(key);
        let mut staging_name = path
            .file_name()
            .ok_or_else(|| config_error("missing agent config filename"))?
            .to_os_string();
        staging_name.push(".tokenfold-stage");
        Ok(Self {
            manifest: dir.join("install.json"),
            backup: dir.join("original"),
            stage: path.with_file_name(staging_name),
            dir,
        })
    }

    fn lock(&self) -> Result<ConfigLock, TokenFoldError> {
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
        Ok(ConfigLock(lock))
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
        // A blocked staging path must not strand the journal without its backup.
        discard(&self.stage)?;
        discard(&self.backup.with_extension("stage"))?;
        discard(&self.backup)?;
        discard(&self.manifest)
    }
}

pub(super) fn doctor_status() -> serde_json::Value {
    let project = std::env::current_dir().ok();
    let inspect = |integration: Integration| {
        let mut configured = false;
        let status = project
            .as_ref()
            .and_then(|root| {
                let path = integration.path(root);
                let state = State::for_path(&path, integration).ok()?;
                installation_status(&path, integration, &state, &mut configured).ok()
            })
            .unwrap_or("unavailable");
        let mut result = serde_json::json!({
            "status": status,
            "owned": matches!(status, "managed" | "drift"),
            "drift": status == "drift",
        });
        if !integration.whole_file() {
            result["configured"] = configured.into();
        }
        result
    };
    let mut result = inspect(Integration::Mcp(None));
    result["vscode_claude"] = inspect(Integration::VSCODE);
    result["output_hook"] = inspect(Integration::ClaudeOutputHook);
    result
}

fn installation_status(
    path: &Path,
    integration: Integration,
    state: &State,
    configured: &mut bool,
) -> Result<&'static str, TokenFoldError> {
    // MCP ownership is entry-scoped; unrelated project edits survive uninstall.
    let (exact, serena) = if integration.whole_file() {
        (false, false)
    } else {
        let bytes = read(path)?;
        let doc = Config::parse(bytes.as_deref().unwrap_or(b"{}"))?;
        *configured = doc.entry.is_some();
        (doc.exact_entry(), doc.exact_serena())
    };
    state.check_directory(true)?;
    let Some(manifest) = state.read_manifest()? else {
        return Ok(if *configured { "unmanaged" } else { "absent" });
    };
    if manifest.vscode_claude != integration.vscode() {
        return Ok("absent");
    }
    if !tokenfold_core::features::is_digest(&manifest.installed)
        || matches!(&manifest.original, Original::Present(hash) if !tokenfold_core::features::is_digest(hash))
    {
        return Err(config_error("invalid installation hash"));
    }
    let intact = if integration.whole_file() {
        check_settings_paths(path, &state.stage)?;
        read(path)?.is_some_and(|bytes| integration.installed(path, &bytes, &manifest.installed))
    } else {
        exact && (manifest.companion_mcp.is_none() || serena)
    };
    Ok(
        if intact && manifest.original.matches(read(&state.backup)?.as_deref()) {
            "managed"
        } else {
            "drift"
        },
    )
}

pub(super) fn codex_global() -> Result<PathBuf, TokenFoldError> {
    let home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".codex")))
        .filter(|dir| dir.is_absolute() && dir.file_name().is_some())
        .ok_or_else(|| config_error("Codex requires an absolute home directory"))?;
    Ok(home.join("config.toml"))
}

pub(super) fn codex_ownership(path: &Path) -> &'static str {
    let kind = Integration::CODEX;
    State::for_path(path, kind)
        .and_then(|state| installation_status(path, kind, &state, &mut false))
        .unwrap_or("unavailable")
}

pub(super) fn owns(path: &Path, integration: Integration) -> Result<bool, TokenFoldError> {
    let state = State::for_path(path, integration)?;
    state.check_directory(true)?;
    Ok(state
        .read_manifest()?
        .is_some_and(|m| m.vscode_claude == integration.vscode()))
}

pub(super) fn install(
    path: &Path,
    integration: Integration,
    dry_run: bool,
) -> Result<bool, TokenFoldError> {
    let state = State::for_path(path, integration)?;
    if integration.whole_file() {
        check_settings_paths(path, &state.stage)?;
    }
    let _lock = if dry_run {
        // The preview is a read-only snapshot, not a guarantee that a later install can lock or write.
        state.check_directory(true)?;
        state.lock_path()?;
        None
    } else {
        Some(state.lock()?)
    };
    if integration.whole_file() && !dry_run {
        check_settings_paths(path, &state.stage)?;
    }
    project::check_hook(integration, &state)?;
    if let Integration::Host(host) = integration {
        host.check_alternates(path)?;
    }
    let current = read(path)?;
    let journal = state.read_manifest()?;
    if journal
        .as_ref()
        .is_some_and(|m| m.vscode_claude != integration.vscode())
    {
        return Err(config_error(
            "another integration owns these settings; uninit it first",
        ));
    }
    if let Some(manifest) = &journal
        && manifest.companion_mcp != integration.companion()
    {
        return Err(config_error(
            "MCP companion selection changed; uninit before reinstalling",
        ));
    }
    let candidate = if integration.whole_file() {
        if let Some(manifest) = journal.as_ref() {
            if current
                .as_deref()
                .is_some_and(|bytes| integration.installed(path, bytes, &manifest.installed))
            {
                let backup = read(&state.backup)?;
                if !manifest.original.matches(backup.as_deref()) {
                    return Err(config_error(
                        "agent settings backup does not match the original",
                    ));
                }
                if matches!(
                    integration,
                    Integration::Codex { .. } | Integration::VscodeClaude { .. }
                ) && hex_sha256(&integration.settings(backup.as_deref())?) != manifest.installed
                {
                    return Err(config_error(
                        "agent options changed; uninit before reinstalling",
                    ));
                }
                if !dry_run {
                    discard(&state.stage)?;
                }
                return Ok(false);
            }
            if !manifest.original.matches(current.as_deref()) {
                return Err(config_error(
                    "owned agent settings changed; no settings changed",
                ));
            }
        }
        Some(integration.settings(current.as_deref())?)
    } else {
        candidate(
            current.as_deref(),
            integration.companion(),
            journal.is_some(),
        )?
    };
    let Some(installed) = candidate else {
        if let Some(manifest) = journal
            && current
                .as_deref()
                .is_some_and(|bytes| integration.installed(path, bytes, &manifest.installed))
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
    install_locked(
        path,
        integration,
        &state,
        dry_run,
        current,
        journal,
        installed,
    )
}

fn install_locked(
    path: &Path,
    integration: Integration,
    state: &State,
    dry_run: bool,
    current: Option<Vec<u8>>,
    journal: Option<Manifest>,
    installed: Vec<u8>,
) -> Result<bool, TokenFoldError> {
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
                vscode_claude: integration.vscode(),
                version: 1,
                original: current.as_deref().map_or(Original::Absent, |bytes| {
                    Original::Present(hex_sha256(bytes))
                }),
                installed: installed_hash,
                companion_mcp: integration.companion(),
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
    if integration.whole_file() && !check_settings_paths(path, &state.stage)? {
        let parent = path.parent().expect("hook settings have a parent");
        #[cfg(unix)]
        let created = {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(parent)
        };
        #[cfg(not(unix))]
        let created = fs::create_dir(parent);
        match created {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error.into()),
        }
        check_settings_paths(path, &state.stage)?;
    }
    publish(path, &state.stage, current.as_deref(), &installed, None)?;
    Ok(true)
}

pub(super) fn uninstall(path: &Path, integration: Integration) -> Result<bool, TokenFoldError> {
    let state = State::for_path(path, integration)?;
    if integration.whole_file() {
        check_settings_paths(path, &state.stage)?;
    }
    let _lock = state.lock()?;
    project::check_hook(integration, &state)?;
    uninstall_locked(path, integration, &state)
}

fn uninstall_locked(
    path: &Path,
    integration: Integration,
    state: &State,
) -> Result<bool, TokenFoldError> {
    if integration.whole_file() {
        check_settings_paths(path, &state.stage)?;
    }
    let current = read(path)?;
    let Some(manifest) = state.read_manifest()? else {
        if integration.whole_file() {
            return Ok(false);
        }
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
    if integration.whole_file() {
        regular(&state.backup.with_extension("stage"))?;
    }
    let backup = read(&state.backup)?;
    if manifest.vscode_claude != integration.vscode() {
        return Err(config_error(
            "another integration owns these settings; not removing it",
        ));
    }
    if backup.is_some() && !manifest.original.matches(backup.as_deref()) {
        return Err(config_error("MCP backup does not match the original"));
    }
    if manifest.original.matches(current.as_deref()) {
        state.finish()?;
        return Ok(false);
    }
    let installed = current
        .as_deref()
        .is_some_and(|bytes| integration.installed(path, bytes, &manifest.installed));
    if integration.whole_file() && !installed {
        return Err(config_error(
            "owned agent settings changed; keeping recovery files",
        ));
    }
    let Some(bytes) = current.as_deref() else {
        return Err(config_error(
            "installed MCP config is missing; keeping recovery files",
        ));
    };
    if installed {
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
        if manifest.companion_mcp.is_none() && doc.entry.is_none() {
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
        let updated = if manifest.companion_mcp.is_some() {
            doc.removed_with_serena()?
        } else {
            doc.removed().expect("an unchanged owned entry exists")
        };
        Config::parse(&updated)?;
        publish(path, &state.stage, Some(bytes), &updated, None)?;
    }
    state.finish()?;
    Ok(true)
}

fn candidate(
    current: Option<&[u8]>,
    companion: Option<Companion>,
    owned: bool,
) -> Result<Option<Vec<u8>>, TokenFoldError> {
    let config = Config::parse(current.unwrap_or(b"{}"))?;
    if companion.is_some() && (config.entry.is_some() || config.serena.is_some()) {
        if owned && config.exact_entry() && config.exact_serena() {
            return Ok(None);
        }
        return Err(config_error(
            "existing tokenfold or serena MCP entry; not replacing it",
        ));
    }
    if config.entry.is_some() {
        if config.exact_entry() {
            return Ok(None);
        }
        return Err(config_error(
            "an existing MCP tokenfold entry is not the installed value; not replacing it",
        ));
    }
    let installed = config.installed(companion.is_some());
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

fn check_settings_paths(path: &Path, stage: &Path) -> Result<bool, TokenFoldError> {
    fn check(path: &Path, directory: bool) -> Result<bool, TokenFoldError> {
        match fs::symlink_metadata(path) {
            Ok(metadata) => {
                #[cfg(windows)]
                let reparse = {
                    use std::os::windows::fs::MetadataExt;
                    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
                    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
                };
                #[cfg(not(windows))]
                let reparse = metadata.file_type().is_symlink();
                let file_type = metadata.file_type();
                if !reparse
                    && (if directory {
                        file_type.is_dir()
                    } else {
                        file_type.is_file()
                    })
                {
                    Ok(true)
                } else {
                    Err(config_error(
                        "agent settings require regular files and an ordinary parent directory",
                    ))
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    let parent = path.parent().expect("hook settings have a parent");
    if !check(parent, true)? {
        return Ok(false);
    }
    check(path, false)?;
    check(stage, false)?;
    Ok(true)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doctor_distinguishes_foreign_owned_and_drifted_integrations_without_repair() {
        let project = std::env::temp_dir().join(format!("tokenfold-doctor-{}", std::process::id()));
        fs::create_dir(&project).unwrap();
        let state = State {
            dir: project.clone(),
            manifest: project.join("install.json"),
            backup: project.join("original"),
            stage: project.join("stage"),
        };
        let path = Integration::Mcp(None).path(&project);
        let inspect = || {
            let mut configured = false;
            let status =
                installation_status(&path, Integration::Mcp(None), &state, &mut configured)
                    .unwrap();
            (status, configured)
        };
        assert_eq!(inspect(), ("absent", false));
        assert_eq!(fs::read_dir(&project).unwrap().count(), 0);
        let installed = candidate(None, None, false).unwrap().unwrap();
        fs::write(&path, &installed).unwrap();
        assert_eq!(inspect(), ("unmanaged", true));
        let record = |bytes: &[u8]| {
            fs::write(
                &state.manifest,
                serde_json::to_vec(&Manifest {
                    vscode_claude: false,
                    version: 1,
                    original: Original::Absent,
                    installed: hex_sha256(bytes),
                    companion_mcp: None,
                })
                .unwrap(),
            )
            .unwrap()
        };
        record(&installed);
        fs::write(&path, [installed.as_slice(), b" "].concat()).unwrap();
        assert_eq!(inspect(), ("managed", true));
        let changed = br#"{"mcpServers":{"tokenfold":{"command":"private-canary"}}}"#;
        fs::write(&path, changed).unwrap();
        assert_eq!(inspect(), ("drift", true));
        assert_eq!(fs::read(&path).unwrap(), changed);
        fs::remove_file(&path).unwrap();
        assert_eq!(inspect(), ("drift", false));

        let hook = Integration::ClaudeOutputHook;
        let settings = hook.path(&project);
        fs::create_dir(settings.parent().unwrap()).unwrap();
        record(b"{}");
        fs::write(&settings, b"{}").unwrap();
        let inspect_hook = || installation_status(&settings, hook, &state, &mut false).unwrap();
        assert_eq!(inspect_hook(), "managed");
        fs::write(&settings, b"{} ").unwrap();
        assert_eq!(inspect_hook(), "drift");
        fs::remove_dir_all(project).unwrap();
    }
}
