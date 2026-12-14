use super::{Action, Path, PathBuf, TokenFoldError};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::windows::{
    ffi::OsStringExt,
    fs::{MetadataExt, OpenOptionsExt},
    process::CommandExt,
};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tokenfold_core::{private_file, retrieval_store::hex_sha256};
use windows_sys::Win32::{
    Globalization::lstrlenW,
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    },
    System::Com::CoTaskMemFree,
    UI::Shell::{
        FOLDERID_LocalAppData, FOLDERID_Profile, FOLDERID_ProgramFiles, FOLDERID_System,
        SHGetKnownFolderPath,
    },
};

mod supervisor;

const UNTRUSTED: &str =
    "Windows service requires unchanged ordinary files in a trusted local profile or Program Files";
const FOREIGN: &str = "cannot verify the current user's Tokenfold service definition";
const MANAGER: &str = "Task Scheduler refused the operation or returned an unverified state";

fn problem(reason: &'static str) -> TokenFoldError {
    TokenFoldError::ConfigError(reason.into())
}

// Never resolve a scheduled action, its manifest or the shell through caller environment variables.
fn folder(id: &windows_sys::core::GUID) -> Result<PathBuf, TokenFoldError> {
    let mut raw = std::ptr::null_mut();
    // SAFETY: id is valid and raw receives the shell-allocated, terminated path for this user.
    let result = unsafe { SHGetKnownFolderPath(id, 0, std::ptr::null_mut(), &mut raw) };
    if raw.is_null() {
        return Err(problem(UNTRUSTED));
    }
    // SAFETY: read only on success; release the shell allocation even on failure.
    let path = unsafe {
        let path = (result >= 0).then(|| {
            std::ffi::OsString::from_wide(std::slice::from_raw_parts(raw, lstrlenW(raw) as usize))
        });
        CoTaskMemFree(raw.cast());
        path
    };
    path.map(PathBuf::from).ok_or_else(|| problem(UNTRUSTED))
}

fn literal(path: &Path) -> Result<&str, TokenFoldError> {
    let text = path.to_str().ok_or_else(|| problem(UNTRUSTED))?;
    if !path.is_absolute()
        || !matches!(text.as_bytes(),[drive,b':',b'\\',..] if drive.is_ascii_alphabetic())
        || text[3..].contains(['%', ':', '"', '/'])
        || text.chars().any(char::is_control)
        || text[3..]
            .split('\\')
            .any(|s| s.is_empty() || s.ends_with(['.', ' ']))
    {
        return Err(problem(UNTRUSTED));
    }
    Ok(text)
}

fn anchor(path: &Path) -> Result<PathBuf, TokenFoldError> {
    [folder(&FOLDERID_Profile)?, folder(&FOLDERID_ProgramFiles)?]
        .into_iter()
        .find(|dir| path.starts_with(dir))
        .ok_or_else(|| problem(UNTRUSTED))
}

fn trusted(path: &Path) -> Result<(), TokenFoldError> {
    let text = literal(path)?;
    anchor(path)?;
    for p in path.ancestors() {
        if fs::symlink_metadata(p)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(problem(UNTRUSTED));
        }
    }
    if fs::canonicalize(path)?
        .to_str()
        .and_then(|s| s.strip_prefix(r"\\?\"))
        != Some(text)
    {
        return Err(problem(UNTRUSTED));
    }
    Ok(())
}

fn manifest_path() -> Result<PathBuf, TokenFoldError> {
    let dir = folder(&FOLDERID_LocalAppData)?;
    trusted(&dir)?;
    Ok(dir.join("Tokenfold.Service.v1.json"))
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Installation {
    generation: String,
    cli: PathBuf,
    proxy: PathBuf,
    config: PathBuf,
    hashes: [String; 3],
}

fn digest(path: &Path, limit: u64) -> Result<(File, String), TokenFoldError> {
    trusted(path)?;
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || meta.len() > limit
    {
        return Err(problem(UNTRUSTED));
    }
    let mut bytes = Vec::new();
    (&file).take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != meta.len() {
        return Err(problem(UNTRUSTED));
    }
    Ok((file, hex_sha256(&bytes)))
}

impl Installation {
    fn new(cli: &Path, proxy: &Path, config: &Path) -> Result<Self, TokenFoldError> {
        if !proxy
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("tokenfold-proxy.exe"))
        {
            return Err(problem(UNTRUSTED));
        }
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(|_| problem(FOREIGN))?;
        let mut job = Self {
            generation: format!("{:032x}", u128::from_ne_bytes(bytes)),
            cli: cli.into(),
            proxy: proxy.into(),
            config: config.into(),
            hashes: Default::default(),
        };
        job.hashes = job.inputs()?.1;
        Ok(job)
    }

    fn inputs(&self) -> Result<([File; 3], [String; 3]), TokenFoldError> {
        let (cli, a) = digest(&self.cli, 256 << 20)?;
        let (proxy, b) = digest(&self.proxy, 256 << 20)?;
        let (config, c) = digest(&self.config, 4 << 20)?;
        Ok(([cli, proxy, config], [a, b, c]))
    }

    fn verified_files(&self) -> Result<[File; 3], TokenFoldError> {
        let (files, hashes) = self.inputs()?;
        if hashes != self.hashes {
            return Err(problem(UNTRUSTED));
        }
        Ok(files)
    }

    fn read(path: &Path, cli: &Path) -> Result<Option<Self>, TokenFoldError> {
        if fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        private_file::open_readonly(path)?
            .take(32769)
            .read_to_end(&mut bytes)?;
        let job: Self = serde_json::from_slice(&bytes).map_err(|_| problem(FOREIGN))?;
        if bytes.len() > 32768
            || job.cli.as_os_str() != cli.as_os_str()
            || job.generation.len() != 32
            || !job
                .generation
                .bytes()
                .all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f'))
            || serde_json::to_vec(&job).map_err(|_| problem(FOREIGN))? != bytes
        {
            return Err(problem(FOREIGN));
        }
        Ok(Some(job))
    }

    fn install(&self, path: &Path) -> Result<(), TokenFoldError> {
        let body = serde_json::to_vec(self).map_err(|_| problem(FOREIGN))?;
        if body.len() > 32768 {
            return Err(problem(FOREIGN));
        }
        let tmp = path.with_extension(format!("{}.tmp", self.generation));
        let mut file = private_file::create_new(&tmp)?;
        file.write_all(&body)?;
        file.sync_all()?;
        drop(file);
        if Self::read(&tmp, &self.cli)?.as_ref() != Some(self) {
            return Err(problem(FOREIGN));
        }
        private_file::publish_new(&tmp, path)?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Absent,
    Idle,
    Running,
}

fn scheduler(op: &str, cli: &Path, generation: &str) -> Result<State, TokenFoldError> {
    let system = folder(&FOLDERID_System)?;
    let root = system.parent().ok_or_else(|| problem(MANAGER))?;
    let ps = system.join(r"WindowsPowerShell\v1.0");
    let local = folder(&FOLDERID_LocalAppData)?;
    let temp = local.join("Temp");
    let mut child = Command::new(ps.join("powershell.exe"))
        .current_dir(&system)
        .env_clear()
        .env("SystemRoot", root)
        .env("WINDIR", root)
        // Supply shell paths from Windows, never from the caller's environment.
        .env("USERPROFILE", folder(&FOLDERID_Profile)?)
        .env("LOCALAPPDATA", &local)
        .env("TEMP", &temp)
        .env("TMP", &temp)
        .env("ProgramFiles", folder(&FOLDERID_ProgramFiles)?)
        .env("ComSpec", system.join("cmd.exe"))
        .env("PATH", &system)
        .env("PSModulePath", ps.join("Modules"))
        .env("TF_OPERATION", op)
        .env("TF_CLI", literal(cli)?)
        .env("TF_ANCHOR", anchor(cli)?)
        .env("TF_ID", generation)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            include_str!("windows/task.ps1"),
        ])
        .creation_flags(0x08000000)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| problem(MANAGER))?;
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return Err(problem(MANAGER)),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(40)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(problem(MANAGER));
            }
        }
    }
    let mut result = String::new();
    child
        .stdout
        .take()
        .ok_or_else(|| problem(MANAGER))?
        .take(32)
        .read_to_string(&mut result)
        .map_err(|_| problem(MANAGER))?;
    match result.as_str() {
        "absent\r\n" => Ok(State::Absent),
        "idle\r\n" => Ok(State::Idle),
        "running\r\n" => Ok(State::Running),
        _ => Err(problem(MANAGER)),
    }
}

pub(crate) fn supervise(generation: &str) -> Result<i32, TokenFoldError> {
    let cli = std::env::current_exe()?;
    let job = Installation::read(&manifest_path()?, &cli)?.ok_or_else(|| problem(FOREIGN))?;
    if job.generation != generation || scheduler("inspect", &cli, generation)? != State::Running {
        return Err(problem(FOREIGN));
    }
    supervisor::supervise(&job)?;
    Ok(0)
}

#[derive(Serialize)]
struct Status {
    state: &'static str,
    enabled: bool,
}

fn handle(
    path: &Path,
    cli: &Path,
    action: &Action,
    proxy: Option<&Path>,
    config: Option<&Path>,
    mut invoke: impl FnMut(&str, &Path, &str) -> Result<State, TokenFoldError>,
) -> Result<Status, TokenFoldError> {
    if matches!(
        action,
        Action::Ensure {
            profile: Some(_),
            ..
        }
    ) {
        return Err(problem("the Claude service profile requires Linux"));
    }
    let _lock = if matches!(action, Action::Status) {
        None
    } else {
        let lock = private_file::open(&path.with_extension("lock"))?;
        lock.try_lock()
            .map_err(|_| problem("another Windows service operation is active"))?;
        Some(lock)
    };
    let mut job = Installation::read(path, cli)?;
    let mut call = |op: &str, known: Option<&Installation>| {
        if Installation::read(path, cli)?.as_ref() != known {
            return Err(problem(FOREIGN));
        }
        invoke(op, cli, known.map_or("", |j| j.generation.as_str()))
    };
    let mut state = call("inspect", job.as_ref())?;
    if state != State::Absent && job.is_none() {
        return Err(problem(FOREIGN));
    }
    if matches!(
        action,
        Action::Ensure {
            installed_only: true,
            ..
        }
    ) && state == State::Absent
    {
        return Err(problem("service ensure requires an installed task"));
    }
    let install = matches!(action, Action::Install { .. } | Action::Ensure { .. });
    if install {
        let proxy = proxy.ok_or_else(|| problem("service install requires --proxy"))?;
        let config = config
            .ok_or_else(|| problem("service install requires an explicit trusted --config"))?;
        if let Some(old) = &job {
            if old.proxy.as_os_str() != proxy.as_os_str()
                || old.config.as_os_str() != config.as_os_str()
            {
                return Err(problem(
                    "service paths differ; uninstall before reinstalling",
                ));
            }
        } else {
            let new = Installation::new(cli, proxy, config)?;
            new.install(path)?;
            job = Some(new);
        }
    }
    let start = matches!(
        action,
        Action::Start | Action::Ensure { .. } | Action::Restart
    );
    // Deny writes and deletion until the scheduler has finished launching the job.
    let _files = if install || start {
        Some(
            job.as_ref()
                .ok_or_else(|| problem("install the Tokenfold service task first"))?
                .verified_files()?,
        )
    } else {
        None
    };
    if install && state == State::Absent {
        if call("validate", job.as_ref())? != State::Absent {
            return Err(problem(FOREIGN));
        }
        state = call("create", job.as_ref())?;
        if state != State::Idle {
            return Err(problem(MANAGER));
        }
    }
    if state == State::Absent && !matches!(action, Action::Status | Action::Uninstall) {
        return Err(problem("install the Tokenfold service task first"));
    }
    if matches!(action, Action::Stop | Action::Restart | Action::Uninstall)
        && state == State::Running
    {
        state = call("stop", job.as_ref())?;
        if state != State::Idle {
            return Err(problem(MANAGER));
        }
    }
    if start && state == State::Idle {
        state = call("start", job.as_ref())?;
        if state != State::Running {
            return Err(problem(MANAGER));
        }
    }
    if matches!(action, Action::Uninstall) && job.is_some() {
        if state == State::Idle {
            state = call("delete", job.as_ref())?;
        }
        if state != State::Absent
            || call("inspect", job.as_ref())? != State::Absent
            || Installation::read(path, cli)? != job
        {
            return Err(problem(FOREIGN));
        }
        fs::remove_file(path)?;
        job = None;
    }
    Ok(Status {
        state: match state {
            State::Absent if job.is_none() => "not_installed",
            State::Absent => "not_loaded",
            State::Idle => "inactive",
            State::Running => "active",
        },
        enabled: state != State::Absent,
    })
}

pub(super) fn run(
    action: &Action,
    proxy: Option<&Path>,
    config: Option<&Path>,
    json: bool,
    quiet: bool,
) -> Result<i32, TokenFoldError> {
    let state = handle(
        &manifest_path()?,
        &std::env::current_exe()?,
        action,
        proxy,
        config,
        scheduler,
    )?;
    if json {
        println!("{}", crate::json_pretty(&state)?);
    } else if !quiet || !matches!(action, Action::Ensure { .. }) {
        println!(
            "Tokenfold user service: {} (enabled: {})",
            state.state, state.enabled
        );
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_lifecycle_binds_definition_and_digests_before_changes() {
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).unwrap();
        let dir = folder(&FOLDERID_LocalAppData)
            .unwrap()
            .join(format!("tf test {:032x}", u128::from_ne_bytes(nonce)));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("service.json");
        let cli = dir.join("tokenfold.exe");
        let proxy = dir.join("tokenfold-proxy.exe");
        let config = dir.join("config.toml");
        for p in [&cli, &proxy, &config] {
            fs::write(p, b"fixture").unwrap();
        }
        let mut cached = None::<String>;
        let mut state = State::Absent;
        let mut applied = Vec::new();
        let mut invoke = |op: &str, exe: &Path, id: &str| {
            assert_eq!(exe, cli);
            if let Some(expected) = &cached
                && expected != id
            {
                return Err(problem(FOREIGN));
            }
            if op != "inspect" {
                applied.push(op.to_owned());
            }
            state = match (op, state) {
                ("inspect", s) => s,
                ("validate", State::Absent) => State::Absent,
                ("create", State::Absent) => {
                    assert_eq!(id.len(), 32);
                    cached = Some(id.to_string());
                    State::Idle
                }
                ("start", State::Idle) => State::Running,
                ("stop", State::Running) => State::Idle,
                ("delete", State::Idle) => {
                    cached = None;
                    State::Absent
                }
                _ => panic!("invalid operation {op}"),
            };
            Ok(state)
        };
        let mut apply = |a: Action| {
            handle(
                &path,
                &cli,
                &a,
                a.installation_proxy(),
                Some(&config),
                &mut invoke,
            )
            .map(|s| (s.state, s.enabled))
        };
        let ensure = |installed_only| Action::Ensure {
            proxy: Some(proxy.clone()),
            profile: None,
            installed_only,
        };
        assert_eq!(apply(Action::Status).unwrap(), ("not_installed", false));
        assert!(apply(ensure(true)).is_err());
        assert!(!path.exists());
        assert_eq!(
            apply(Action::Install {
                proxy: Some(proxy.clone())
            })
            .unwrap(),
            ("inactive", true)
        );
        assert_eq!(apply(ensure(true)).unwrap(), ("active", true));
        assert_eq!(apply(ensure(false)).unwrap(), ("active", true));
        let original = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        assert!(apply(Action::Uninstall).is_err());
        Installation::new(&cli, &proxy, &config)
            .unwrap()
            .install(&path)
            .unwrap();
        assert!(apply(Action::Stop).is_err());
        assert!(apply(Action::Uninstall).is_err());
        fs::write(&path, &original).unwrap();
        for p in [&cli, &proxy, &config] {
            fs::write(p, b"replaced").unwrap();
            assert!(apply(Action::Restart).is_err());
            fs::write(p, b"fixture").unwrap();
        }
        assert_eq!(apply(Action::Restart).unwrap(), ("active", true));
        assert_eq!(apply(Action::Stop).unwrap(), ("inactive", true));
        assert_eq!(apply(Action::Start).unwrap(), ("active", true));
        fs::remove_file(&proxy).unwrap();
        assert_eq!(apply(Action::Uninstall).unwrap(), ("not_installed", false));
        assert_eq!(
            applied,
            [
                "validate", "create", "start", "stop", "start", "stop", "start", "stop", "delete"
            ]
        );
        assert!(!path.exists());
        for p in [cli, config, path.with_extension("lock")] {
            fs::remove_file(p).unwrap();
        }
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn nonliteral_action_paths_are_not_accepted() {
        for path in [
            r"\\server\share\x.exe",
            r"C:\dir\\x.exe",
            r"C:\a\..\x.exe",
            r"C:\dir\file:stream",
            r"C:\bad.\x.exe",
            r"C:\%USERPROFILE%\x.exe",
            r"C:\x \a.exe",
            r"relative.exe",
        ] {
            assert!(literal(Path::new(path)).is_err());
        }
    }

    #[test]
    #[ignore = "Windows Task Scheduler validation only; never registers a task"]
    fn scheduler_validates_without_installing() {
        let cli = std::env::current_exe().unwrap();
        assert_eq!(scheduler("inspect", &cli, "").unwrap(), State::Absent);
        assert_eq!(
            scheduler("validate", &cli, "12345678901234567890123456789012").unwrap(),
            State::Absent
        );
        assert_eq!(scheduler("inspect", &cli, "").unwrap(), State::Absent);
    }
}
