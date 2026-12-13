use std::path::{Path, PathBuf};

use clap::{Subcommand, ValueEnum};
use serde::Serialize;
use tokenfold_core::TokenFoldError;

mod container;
#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
mod macos;
#[cfg(windows)]
pub(super) mod windows;

#[derive(Clone, Copy, ValueEnum)]
pub(super) enum Runtime {
    Docker,
    Podman,
}

pub(super) const PROFILE_PORT: u16 = 8787;

#[derive(Clone, Copy, Serialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub(super) enum Profile {
    Claude,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ActiveProfile {
    pub(super) registry: PathBuf,
    pub(super) pid: u32,
    pub(super) unit_sha256: String,
}

pub(super) fn active_profile(profile: Profile) -> Option<ActiveProfile> {
    #[cfg(target_os = "linux")]
    return linux::manager()
        .ok()?
        .active_profile(profile)
        .ok()
        .flatten();
    #[cfg(not(target_os = "linux"))]
    {
        let _ = profile;
        None
    }
}

#[derive(Subcommand)]
pub(super) enum Action {
    /// Install and enable the service without starting it.
    Install {
        /// Absolute path to the trusted native tokenfold-proxy (required without --runtime).
        #[arg(long, required_unless_present = "runtime", conflicts_with = "runtime")]
        proxy: Option<PathBuf>,
    },
    /// Install, enable, and start the service if needed.
    Ensure {
        /// Absolute path to the trusted native tokenfold-proxy (required without --runtime).
        #[arg(long, required_unless_present = "runtime", conflicts_with = "runtime")]
        proxy: Option<PathBuf>,
        /// Install an isolated service for explicit warm joins by Claude Code.
        #[arg(long, value_enum)]
        profile: Option<Profile>,
        /// Require a matching, already enabled unit; never install or enable it.
        #[arg(long)]
        installed_only: bool,
    },
    Start,
    Stop,
    Restart,
    Status,
    Uninstall,
}

impl Action {
    fn installation_proxy(&self) -> Option<&Path> {
        match self {
            Self::Install { proxy } | Self::Ensure { proxy, .. } => proxy.as_deref(),
            _ => None,
        }
    }
}

pub(super) fn run(
    action: Action,
    runtime: Option<Runtime>,
    config: Option<&Path>,
    json: bool,
    quiet: bool,
) -> Result<i32, TokenFoldError> {
    if let Some(runtime) = runtime {
        return container::run(&action, runtime, config, json, quiet);
    }
    let proxy = action.installation_proxy();
    #[cfg(target_os = "linux")]
    return linux::run(&action, proxy, config, json, quiet);
    #[cfg(target_os = "macos")]
    return macos::run(&action, proxy, config, json, quiet);
    #[cfg(windows)]
    return windows::run(&action, proxy, config, json, quiet);
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = (proxy, config, json, quiet);
        Err(TokenFoldError::ConfigError(
            "native service management requires Linux, macOS or Windows".into(),
        ))
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use serde::Serialize;
    use std::fs::{self, File, OpenOptions};
    use std::io::{self, Read, Write};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, symlink};
    use std::process::Command;

    const UNIT: &str = "tokenfold.service";
    const HEADER: &str = "# Tokenfold managed unit v1\n[Unit]\nDescription=Tokenfold loopback proxy\n\n[Service]\nType=exec\nExecStart=\"";
    const ARG: &str = "\" --config \"";
    const BIND: &str = "\" --bind 127.0.0.1:8787";
    const CLAUDE_PROFILE: &str =
        " --upstream https://api.anthropic.com --client-usage uncompressed --preset balanced";
    const CLAUDE_SERVICE: &str = " --claude-service";
    const PROFILE_DATA: &str = "\nEnvironment=\"TOKENFOLD_DATA_DIR=";
    const FOOTER: &str =
        "\nRestart=on-failure\nRestartSec=2s\n\n[Install]\nWantedBy=default.target\n";
    const SHOW: &[&str] = &[
        "show",
        "--all",
        "--property=LoadState,ActiveState,FragmentPath,DropInPaths,NeedDaemonReload,MainPID",
        UNIT,
    ];
    const MAX_UNIT: usize = 4096;
    const FOREIGN: &str = "refusing to manage a foreign, edited, or overridden tokenfold.service";

    fn problem(reason: &'static str) -> TokenFoldError {
        TokenFoldError::ConfigError(reason.into())
    }

    pub(super) fn run(
        action: &Action,
        proxy: Option<&Path>,
        config: Option<&Path>,
        json: bool,
        quiet: bool,
    ) -> Result<i32, TokenFoldError> {
        let mut service = manager()?;
        let state = service.handle(action, proxy, config)?;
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

    type UserManager = Service<fn(&[&str]) -> Result<String, TokenFoldError>>;

    pub(super) fn manager() -> Result<UserManager, TokenFoldError> {
        let uid = fs::metadata("/proc/self")?.uid();
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|value| PathBuf::from(value).join(".config")))
            .ok_or_else(|| {
                problem("set an absolute HOME or XDG_CONFIG_HOME to manage a user service")
            })?;
        Ok(Service {
            paths: Paths::new(base, uid)?,
            run: systemctl,
        })
    }

    fn systemctl(args: &[&str]) -> Result<String, TokenFoldError> {
        let output = Command::new("/usr/bin/systemctl")
            .args(["--user", "--no-pager", "--no-ask-password"])
            .args(args)
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("DBUS_SYSTEM_BUS_ADDRESS")
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|_| {
                problem("could not run /usr/bin/systemctl; a systemd user manager is required")
            })?;
        if !output.status.success() {
            return Err(problem(
                "systemctl --user failed; verify that the local user manager is running",
            ));
        }
        String::from_utf8(output.stdout)
            .map_err(|_| problem("invalid systemd user manager response"))
    }

    pub(super) struct Paths {
        base: PathBuf,
        uid: u32,
        pub(super) unit: PathBuf,
        pub(super) enable: PathBuf,
    }

    impl Paths {
        pub(super) fn new(base: PathBuf, uid: u32) -> Result<Self, TokenFoldError> {
            if !base.is_absolute() || base.parent().is_none() {
                return Err(problem(
                    "service configuration requires an absolute user config directory",
                ));
            }
            let user = base.join("systemd/user");
            Ok(Self {
                base,
                uid,
                unit: user.join(UNIT),
                enable: user.join("default.target.wants").join(UNIT),
            })
        }

        fn directories(&self, create: bool) -> Result<(), TokenFoldError> {
            let user = self.unit.parent().unwrap();
            for dir in [
                &self.base,
                user.parent().unwrap(),
                user,
                self.enable.parent().unwrap(),
            ] {
                if optional_metadata(dir)?.is_none() {
                    if !create {
                        return Ok(());
                    }
                    self.checked_directory(dir.parent().unwrap())?;
                    create_private_directory(dir)?;
                }
                self.checked_directory(dir)?;
            }
            Ok(())
        }

        fn checked_directory(&self, dir: &Path) -> Result<(), TokenFoldError> {
            let metadata = fs::symlink_metadata(dir)?;
            if !metadata.file_type().is_dir()
                || metadata.uid() != self.uid
                || metadata.mode() & 0o022 != 0
                || fs::canonicalize(dir)? != dir
            {
                return Err(problem(
                    "service directory must be ordinary and writable only by the current user",
                ));
            }
            Ok(())
        }

        fn profile_data(
            &self,
            base: &Path,
            profile: Profile,
            create: bool,
        ) -> Result<PathBuf, TokenFoldError> {
            self.checked_directory(base)?;
            let parent = base.join("services");
            let name = match profile {
                Profile::Claude => "claude",
            };
            let data = parent.join(name);
            for path in [&parent, &data] {
                if create && optional_metadata(path)?.is_none() {
                    create_private_directory(path)?;
                }
                self.checked_directory(path)?;
            }
            if fs::symlink_metadata(&data)?.mode() & 0o077 != 0 || safe_unit_path(&data).is_none() {
                return Err(problem(
                    "service profile data requires a private, literal directory",
                ));
            }
            Ok(data)
        }

        fn read_unit(&self) -> Result<Option<String>, TokenFoldError> {
            let Some(before) = optional_metadata(&self.unit)? else {
                return Ok(None);
            };
            if !owned_unit_file(&before, self.uid) {
                return Err(problem(FOREIGN));
            }
            let file = File::from(
                rustix::fs::open(
                    &self.unit,
                    rustix::fs::OFlags::RDONLY
                        | rustix::fs::OFlags::NOFOLLOW
                        | rustix::fs::OFlags::NONBLOCK
                        | rustix::fs::OFlags::CLOEXEC,
                    rustix::fs::Mode::empty(),
                )
                .map_err(io::Error::from)?,
            );
            let actual = file.metadata()?;
            if !owned_unit_file(&actual, self.uid)
                || (before.dev(), before.ino()) != (actual.dev(), actual.ino())
            {
                return Err(problem(FOREIGN));
            }
            let mut bytes = String::new();
            file.take(MAX_UNIT as u64 + 1)
                .read_to_string(&mut bytes)
                .map_err(|_| problem(FOREIGN))?;
            if bytes.len() > MAX_UNIT || unit_paths(&bytes).is_none() {
                return Err(problem(FOREIGN));
            }
            Ok(Some(bytes))
        }

        fn enabled(&self) -> Result<bool, TokenFoldError> {
            let Some(meta) = optional_metadata(&self.enable)? else {
                return Ok(false);
            };
            if meta.uid() != self.uid
                || !meta.file_type().is_symlink()
                || fs::read_link(&self.enable)? != self.unit
            {
                return Err(problem("refusing to replace a foreign service enable link"));
            }
            Ok(true)
        }

        fn install_file(&self, body: &str) -> Result<(), TokenFoldError> {
            let stage = self.unit.with_extension(format!(
                "service.{}.tmp",
                tokenfold_core::stats::generate_request_id()
            ));
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&stage)?;
            let original = file.metadata();
            let result = file
                .write_all(body.as_bytes())
                .and_then(|()| file.sync_all())
                .and_then(|()| fs::hard_link(&stage, &self.unit));
            drop(file);
            let cleanup = fs::remove_file(&stage);
            result?;
            if let Err(error) = cleanup {
                if let (Ok(original), Ok(current)) = (original, fs::symlink_metadata(&self.unit))
                    && current.is_file()
                    && current.dev() == original.dev()
                    && current.ino() == original.ino()
                {
                    let _ = fs::remove_file(&self.unit);
                }
                return Err(error.into());
            }
            Ok(())
        }
    }

    fn owned_unit_file(metadata: &fs::Metadata, uid: u32) -> bool {
        metadata.file_type().is_file()
            && metadata.uid() == uid
            && metadata.nlink() == 1
            && metadata.mode() & 0o022 == 0
            && metadata.len() <= MAX_UNIT as u64
    }

    fn create_private_directory(path: &Path) -> io::Result<()> {
        match fs::DirBuilder::new().mode(0o700).create(path) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            result => result,
        }
    }

    fn optional_metadata(path: &Path) -> Result<Option<fs::Metadata>, TokenFoldError> {
        match fs::symlink_metadata(path) {
            Ok(meta) => Ok(Some(meta)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn safe_unit_path(path: &Path) -> Option<&str> {
        path.is_absolute()
            .then_some(path.to_str())
            .flatten()
            .filter(|text| {
                !text
                    .chars()
                    .any(|ch| ch.is_control() || matches!(ch, '"' | '\\' | '%' | '$'))
            })
    }

    fn unit_paths(body: &str) -> Option<(&Path, &Path, Option<&Path>)> {
        let (proxy, rest) = body
            .strip_prefix(HEADER)?
            .strip_suffix(FOOTER)?
            .split_once(ARG)?;
        let (config, tail) = rest.split_once(BIND)?;
        let (proxy, config) = (Path::new(proxy), Path::new(config));
        safe_unit_path(proxy)?;
        safe_unit_path(config)?;
        let data = if tail.is_empty() {
            None
        } else {
            // Continue to recognize exactly the pre-release stanza for cleanup.
            let tail = tail.strip_prefix(CLAUDE_PROFILE)?;
            let tail = tail.strip_prefix(CLAUDE_SERVICE).unwrap_or(tail);
            let path = Path::new(tail.strip_prefix(PROFILE_DATA)?.strip_suffix('"')?);
            safe_unit_path(path)?;
            Some(path)
        };
        Some((proxy, config, data))
    }

    fn trusted_file(input: &Path, uid: u32, executable: bool) -> Result<PathBuf, TokenFoldError> {
        if safe_unit_path(input).is_none() {
            return Err(problem(
                "service proxy and config require literal absolute paths",
            ));
        }
        let path = fs::canonicalize(input)?;
        let meta = fs::symlink_metadata(&path)?;
        if safe_unit_path(&path).is_none()
            || !meta.file_type().is_file()
            || (meta.uid() != uid && meta.uid() != 0)
            || meta.mode() & 0o022 != 0
            || (executable && meta.mode() & 0o111 == 0)
        {
            return Err(problem(
                "service proxy and config must be trusted ordinary files",
            ));
        }
        Ok(path)
    }

    #[derive(Serialize)]
    pub(super) struct State {
        pub(super) state: &'static str,
        enabled: bool,
        #[serde(skip)]
        pid: Option<u32>,
    }

    pub(super) struct Service<R> {
        pub(super) paths: Paths,
        pub(super) run: R,
    }

    impl<R: FnMut(&[&str]) -> Result<String, TokenFoldError>> Service<R> {
        fn inspect(&mut self, owned: bool, enabled: bool) -> Result<State, TokenFoldError> {
            let output = (self.run)(SHOW)?;
            let mut values = [None; 6];
            for line in output.lines() {
                let (key, value) = line
                    .split_once('=')
                    .ok_or_else(|| problem("invalid systemd user manager response"))?;
                let slot = match key {
                    "LoadState" => &mut values[0],
                    "ActiveState" => &mut values[1],
                    "FragmentPath" => &mut values[2],
                    "DropInPaths" => &mut values[3],
                    "NeedDaemonReload" => &mut values[4],
                    "MainPID" => &mut values[5],
                    _ => continue,
                };
                if slot.replace(value).is_some() {
                    return Err(problem("invalid systemd user manager response"));
                }
            }
            let [
                Some(load),
                Some(active),
                Some(fragment),
                Some(""),
                Some(reload),
                pid,
            ] = values
            else {
                return Err(problem(FOREIGN));
            };
            let state = match (load, active, fragment, reload) {
                ("not-found", "inactive", "", "no" | "") => {
                    if owned {
                        "not_loaded"
                    } else {
                        "not_installed"
                    }
                }
                ("loaded", active, path, "no") if owned && Path::new(path) == self.paths.unit => {
                    match active {
                        "active" => "active",
                        "inactive" => "inactive",
                        "failed" => "failed",
                        "activating" => "activating",
                        "deactivating" => "deactivating",
                        "reloading" => "reloading",
                        _ => "unknown",
                    }
                }
                _ => return Err(problem(FOREIGN)),
            };
            let pid = pid
                .and_then(|value| value.parse().ok())
                .filter(|pid| *pid != 0);
            Ok(State {
                state,
                enabled,
                pid,
            })
        }

        pub(super) fn active_profile(
            &mut self,
            profile: Profile,
        ) -> Result<Option<ActiveProfile>, TokenFoldError> {
            self.active_profile_in(profile, &tokenfold_core::paths::data_dir())
        }

        pub(super) fn active_profile_in(
            &mut self,
            profile: Profile,
            data_base: &Path,
        ) -> Result<Option<ActiveProfile>, TokenFoldError> {
            self.paths.directories(false)?;
            let Some(owned) = self.paths.read_unit()? else {
                return Ok(None);
            };
            let (proxy, config, Some(installed)) =
                unit_paths(&owned).ok_or_else(|| problem(FOREIGN))?
            else {
                return Ok(None);
            };
            let data = self.paths.profile_data(data_base, profile, false)?;
            if installed != data
                || !self.paths.enabled()?
                || trusted_file(proxy, self.paths.uid, true)? != proxy
                || trusted_file(config, self.paths.uid, false)? != config
            {
                return Ok(None);
            }
            let registry = data.join("run");
            self.paths.checked_directory(&registry)?;
            let state = self.inspect(true, true)?;
            Ok(state
                .pid
                .filter(|_| state.state == "active")
                .map(|pid| ActiveProfile {
                    registry,
                    pid,
                    unit_sha256: tokenfold_core::retrieval_store::hex_sha256(owned.as_bytes()),
                }))
        }

        pub(super) fn handle(
            &mut self,
            action: &Action,
            proxy: Option<&Path>,
            config: Option<&Path>,
        ) -> Result<State, TokenFoldError> {
            self.handle_in(action, proxy, config, &tokenfold_core::paths::data_dir())
        }

        pub(super) fn handle_in(
            &mut self,
            action: &Action,
            proxy: Option<&Path>,
            config: Option<&Path>,
            data_base: &Path,
        ) -> Result<State, TokenFoldError> {
            self.paths.directories(false)?;
            let owned = self.paths.read_unit()?;
            let enabled = self.paths.enabled()?;
            if enabled && owned.is_none() {
                return Err(problem(FOREIGN));
            }
            if matches!(
                action,
                Action::Ensure {
                    installed_only: true,
                    ..
                }
            ) && (owned.is_none() || !enabled)
            {
                return Err(problem(
                    "service ensure requires an installed, enabled unit",
                ));
            }
            let state = self.inspect(owned.is_some(), enabled)?;
            let args = match action {
                Action::Install { .. } | Action::Ensure { .. } => {
                    return self.install(
                        proxy.ok_or_else(|| problem("service install requires --proxy"))?,
                        config.ok_or_else(|| {
                            problem("service install requires an explicit trusted --config")
                        })?,
                        action,
                        data_base,
                        owned.as_deref(),
                        &state,
                    );
                }
                Action::Status => return Ok(state),
                Action::Uninstall => {
                    let Some(body) = owned else { return Ok(state) };
                    if state.state != "not_loaded" {
                        (self.run)(&["stop", UNIT])?;
                    }
                    self.remove_owned(&body, enabled, true)?;
                    (self.run)(&["daemon-reload"])?;
                    return self.inspect(false, false);
                }
                Action::Start => "start",
                Action::Stop => "stop",
                Action::Restart => "restart",
            };
            if matches!(state.state, "not_loaded" | "not_installed") {
                return Err(problem(
                    "service is not loaded; use service ensure with trusted proxy and config paths",
                ));
            }
            if args != "stop" {
                let (proxy, config, _) =
                    unit_paths(owned.as_deref().ok_or_else(|| problem(FOREIGN))?)
                        .ok_or_else(|| problem(FOREIGN))?;
                if trusted_file(proxy, self.paths.uid, true)? != proxy
                    || trusted_file(config, self.paths.uid, false)? != config
                {
                    return Err(problem(
                        "service proxy or config has changed path; reinstall the service",
                    ));
                }
            }
            (self.run)(&[args, UNIT])?;
            self.inspect(true, enabled)
        }

        fn install(
            &mut self,
            proxy: &Path,
            config: &Path,
            action: &Action,
            data_base: &Path,
            owned: Option<&str>,
            state: &State,
        ) -> Result<State, TokenFoldError> {
            let proxy = trusted_file(proxy, self.paths.uid, true)?;
            let config = trusted_file(config, self.paths.uid, false)?;
            let proxy =
                safe_unit_path(&proxy).ok_or_else(|| problem("invalid service proxy path"))?;
            let config =
                safe_unit_path(&config).ok_or_else(|| problem("invalid service config path"))?;
            let start = matches!(action, Action::Ensure { .. });
            let profile = match action {
                Action::Ensure { profile, .. } => *profile,
                _ => None,
            };

            let mut body = format!("{HEADER}{proxy}{ARG}{config}{BIND}");
            if matches!(profile, Some(Profile::Claude)) {
                let data = data_base.join("services/claude");
                body.push_str(CLAUDE_PROFILE);
                body.push_str(CLAUDE_SERVICE);
                body.push_str(PROFILE_DATA);
                body.push_str(
                    safe_unit_path(&data)
                        .ok_or_else(|| problem("invalid service profile data path"))?,
                );
                body.push('"');
            }
            body.push_str(FOOTER);
            if body.len() > MAX_UNIT || owned.is_some_and(|old| old != body) {
                return Err(problem(
                    "service differs from this configuration; uninstall before reinstalling",
                ));
            }
            if let Some(profile) = profile {
                let data = self.paths.profile_data(data_base, profile, true)?;
                // Don't let the service manager's umask determine registry permissions.
                let registry = data.join("run");
                create_private_directory(&registry)?;
                self.paths.checked_directory(&registry)?;
            }
            self.paths.directories(true)?;
            let mut created_unit = false;
            let mut created_link = false;
            let mut attempted_start = false;
            let outcome = (|| {
                if owned.is_none() {
                    self.paths.install_file(&body)?;
                    created_unit = true;
                }
                if !state.enabled {
                    symlink(&self.paths.unit, &self.paths.enable)?;
                    created_link = true;
                }
                if created_unit || created_link || state.state == "not_loaded" {
                    (self.run)(&["daemon-reload"])?;
                }
                let loaded = self.inspect(true, true)?;
                if loaded.state == "not_loaded" {
                    return Err(problem("the manager did not load the installed service"));
                }
                if start && loaded.state != "active" {
                    attempted_start = true;
                    (self.run)(&["start", UNIT])?;
                    return self.inspect(true, true);
                }
                Ok(loaded)
            })();
            if outcome.is_err() && (created_unit || created_link) {
                if created_unit && attempted_start && self.inspect(true, true).is_ok() {
                    let _ = (self.run)(&["stop", UNIT]);
                }
                if self
                    .remove_owned(&body, created_link, created_unit)
                    .is_err()
                {
                    return Err(problem(
                        "service install failed and owned-file rollback could not finish",
                    ));
                }
                let _ = (self.run)(&["daemon-reload"]);
            }
            outcome
        }

        fn remove_owned(&self, body: &str, link: bool, unit: bool) -> Result<(), TokenFoldError> {
            self.paths.directories(false)?;
            if self.paths.read_unit()?.as_deref() != Some(body) {
                return Err(problem(FOREIGN));
            }
            if link && self.paths.enabled()? {
                fs::remove_file(&self.paths.enable)?;
            }
            if unit {
                fs::remove_file(&self.paths.unit)?;
            }
            Ok(())
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::linux::{Paths, Service};
    use super::{Action, Path, PathBuf, Profile, TokenFoldError};
    use std::cell::{Cell, RefCell};
    use std::fs;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "tokenfold-service-{}",
                tokenfold_core::stats::generate_request_id()
            ));
            fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn fake_manager_lifecycle_only_touches_the_owned_unit_and_enable_link() {
        let root = Scratch::new();
        let paths =
            Paths::new(root.0.join("config"), fs::metadata(&root.0).unwrap().uid()).unwrap();
        let unit = paths.unit.clone();
        let enable = paths.enable.clone();
        let calls = RefCell::new(Vec::<Vec<String>>::new());
        let active = Cell::new(false);
        let run = |args: &[&str]| {
            calls
                .borrow_mut()
                .push(args.iter().map(|arg| (*arg).into()).collect());
            match args[0] {
                "show" => Ok(fake_show(
                    unit.is_file().then_some(unit.as_path()),
                    active.get(),
                    "",
                )),
                "start" | "restart" => {
                    active.set(true);
                    Ok(String::new())
                }
                "stop" => {
                    active.set(false);
                    Ok(String::new())
                }
                "daemon-reload" => Ok(String::new()),
                _ => panic!("unexpected manager call: {args:?}"),
            }
        };
        let proxy = root.0.join("trusted proxy");
        let config = root.0.join("proxy settings.toml");
        fs::write(&proxy, "synthetic executable").unwrap();
        fs::set_permissions(&proxy, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(&config, "[proxy]\nbind = '0.0.0.0:9000'\n").unwrap();

        let mut service = Service { paths, run };
        assert_eq!(
            service.handle(&Action::Status, None, None).unwrap().state,
            "not_installed"
        );
        assert!(!unit.exists());
        let ensure = Action::Ensure {
            proxy: Some(proxy.clone()),
            profile: None,
            installed_only: true,
        };
        assert!(
            service
                .handle(&ensure, Some(&proxy), Some(&config))
                .is_err()
        );
        assert!(!unit.exists() && !enable.exists() && !active.get());
        let install = Action::Install {
            proxy: Some(proxy.clone()),
        };
        service
            .handle(&install, Some(&proxy), Some(&config))
            .unwrap();
        assert!(!active.get());
        let bytes = fs::read_to_string(&unit).unwrap();
        assert!(bytes.contains("--bind 127.0.0.1:8787"));
        assert!(bytes.contains("Type=exec\nExecStart="));
        assert!(bytes.contains("Restart=on-failure"));
        assert!(bytes.contains("\" --config \""));
        assert_eq!(fs::read_link(&enable).unwrap(), unit);
        fs::remove_file(&enable).unwrap();
        assert!(
            service
                .handle(&ensure, Some(&proxy), Some(&config))
                .is_err()
        );
        assert!(!enable.exists() && !active.get());
        symlink(&unit, &enable).unwrap();
        service
            .handle(&ensure, Some(&proxy), Some(&config))
            .unwrap();
        assert!(active.get());
        assert_eq!(fs::read_to_string(&unit).unwrap(), bytes);
        service.handle(&Action::Restart, None, None).unwrap();
        service.handle(&Action::Stop, None, None).unwrap();
        assert!(!active.get());
        service.handle(&Action::Start, None, None).unwrap();
        service.handle(&Action::Uninstall, None, None).unwrap();
        assert!(!active.get());
        assert!(!unit.exists() && fs::symlink_metadata(enable).is_err());
        assert!(calls.borrow().iter().all(|args| args[0] == "daemon-reload"
            || (args.last().unwrap() == "tokenfold.service"
                && (args[0] != "show" || args.iter().any(|arg| arg == "--all")))));
    }

    #[test]
    fn fake_manager_refuses_foreign_units_drop_ins_and_links_and_rolls_back_failures() {
        let root = Scratch::new();
        let paths =
            Paths::new(root.0.join("config"), fs::metadata(&root.0).unwrap().uid()).unwrap();
        let unit = paths.unit.clone();
        let enable = paths.enable.clone();
        let proxy = root.0.join("proxy");
        let config = root.0.join("proxy.toml");
        fs::write(&proxy, "synthetic executable").unwrap();
        fs::set_permissions(&proxy, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(&config, "[proxy]\n").unwrap();
        let install = Action::Install {
            proxy: Some(proxy.clone()),
        };
        let fail_reload = Cell::new(true);
        let drops = Cell::new("");
        let needs_reload = Cell::new(false);
        let foreign = Cell::new(false);
        let run = |args: &[&str]| match args[0] {
            "show" => Ok(fake_show(
                if foreign.get() {
                    Some(proxy.as_path())
                } else {
                    unit.is_file().then_some(unit.as_path())
                },
                false,
                drops.get(),
            )
            .replace(
                "NeedDaemonReload=no",
                if needs_reload.get() {
                    "NeedDaemonReload=yes"
                } else {
                    "NeedDaemonReload=no"
                },
            )),
            "daemon-reload" if fail_reload.get() => {
                Err(TokenFoldError::ConfigError("fixture reload failure".into()))
            }
            "daemon-reload" => Ok(String::new()),
            _ => panic!("unexpected manager call: {args:?}"),
        };
        let mut service = Service { paths, run };
        foreign.set(true);
        assert!(
            service
                .handle(&install, Some(&proxy), Some(&config))
                .is_err()
        );
        assert!(!unit.exists());
        foreign.set(false);
        assert!(
            service
                .handle(&install, Some(&proxy), Some(&config))
                .is_err()
        );
        assert!(!unit.exists() && fs::symlink_metadata(&enable).is_err());
        fail_reload.set(false);
        std::os::unix::fs::symlink(&proxy, &enable).unwrap();
        assert!(
            service
                .handle(&install, Some(&proxy), Some(&config))
                .is_err()
        );
        assert_eq!(fs::read_link(&enable).unwrap(), proxy);
        assert!(!unit.exists());
        fs::remove_file(&enable).unwrap();
        fs::write(&unit, "[Service]\nExecStart=/foreign\n").unwrap();
        assert!(
            service
                .handle(&install, Some(&proxy), Some(&config))
                .is_err()
        );
        assert_eq!(
            fs::read_to_string(&unit).unwrap(),
            "[Service]\nExecStart=/foreign\n"
        );
        fs::remove_file(&unit).unwrap();
        service
            .handle(&install, Some(&proxy), Some(&config))
            .unwrap();
        needs_reload.set(true);
        assert!(service.handle(&Action::Start, None, None).is_err());
        needs_reload.set(false);
        drops.set("/foreign/override.conf");
        assert!(service.handle(&Action::Uninstall, None, None).is_err());
        assert!(unit.exists());
    }

    #[test]
    fn profile_ensure_owns_private_data_and_exposes_only_the_active_manager_pid() {
        let root = Scratch::new();
        let base = root.0.join("data");
        fs::DirBuilder::new().mode(0o700).create(&base).unwrap();
        let config_home = root.0.join("config");
        let paths = Paths::new(config_home.clone(), fs::metadata(&root.0).unwrap().uid()).unwrap();
        let unit = paths.unit.clone();
        let data = base.join("services/claude");
        let registry = data.join("run");
        let proxy = root.0.join("proxy");
        let config = root.0.join("trusted config.toml");
        fs::write(&proxy, "test binary").unwrap();
        fs::set_permissions(&proxy, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(&config, "[proxy]\n").unwrap();
        fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();

        let active = Cell::new(false);
        let drops = Cell::new("");
        let starts = Cell::new(0);
        let run = |args: &[&str]| match args[0] {
            "show" => Ok(format!(
                "{}MainPID={}\n",
                fake_show(
                    unit.is_file().then_some(unit.as_path()),
                    active.get(),
                    drops.get()
                ),
                if active.get() { 8080 } else { 0 },
            )),
            "start" => {
                starts.set(starts.get() + 1);
                active.set(true);
                Ok(String::new())
            }
            "stop" => {
                active.set(false);
                Ok(String::new())
            }
            "daemon-reload" => {
                assert_eq!(
                    fs::metadata(&registry)
                        .expect(
                            "ensure must create the private registry before activating the unit"
                        )
                        .mode()
                        & 0o777,
                    0o700
                );
                assert_eq!(fs::metadata(&config_home).unwrap().mode() & 0o022, 0);
                Ok(String::new())
            }
            _ => panic!("unexpected systemd operation"),
        };
        let mut service = Service { paths, run };
        let ensure = Action::Ensure {
            installed_only: false,
            proxy: Some(proxy.clone()),
            profile: Some(Profile::Claude),
        };
        for _ in 0..2 {
            let state = service
                .handle_in(&ensure, Some(&proxy), Some(&config), &base)
                .unwrap();
            assert_eq!(state.state, "active");
        }
        assert_eq!(starts.get(), 1);
        assert_eq!(fs::metadata(&data).unwrap().mode() & 0o777, 0o700);
        let body = fs::read_to_string(&unit).unwrap();
        assert!(body.contains(
            "--upstream https://api.anthropic.com --client-usage uncompressed --preset balanced"
        ));
        assert!(body.contains(&format!(
            "Environment=\"TOKENFOLD_DATA_DIR={}\"",
            data.display()
        )));
        let exec = body
            .lines()
            .find_map(|line| line.strip_prefix("ExecStart="))
            .unwrap();
        let positional = format!("\"{}\" --config \"{}\" ", proxy.display(), config.display());
        let mut proxy_argv = vec![
            "tokenfold-proxy".into(),
            "--config".into(),
            config.clone().into_os_string(),
        ];
        proxy_argv.extend(
            exec.strip_prefix(&positional)
                .unwrap()
                .split_ascii_whitespace()
                .map(std::ffi::OsString::from),
        );
        let resolved =
            tokenfold_core::config::proxy::resolve_proxy_args(proxy_argv.clone()).unwrap();
        assert!(
            resolved.args.uses_default_upstream_transport(),
            "generated Claude service has incompatible default upstream timeout: {} seconds",
            resolved.args.upstream_timeout_secs
        );
        assert!(!resolved.args.launch_stdio);

        // Restarting with a trusted config can still change this limit, even for a managed profile.
        fs::write(&config, "[proxy]\nupstream_timeout_secs = 420\n").unwrap();
        let overridden = tokenfold_core::config::proxy::resolve_proxy_args(proxy_argv).unwrap();
        assert_eq!(overridden.args.upstream_timeout_secs, 420);
        assert!(!overridden.args.uses_default_upstream_transport());
        assert!(!base.join("run").exists());
        let verified = service
            .active_profile_in(Profile::Claude, &base)
            .unwrap()
            .unwrap();
        assert_eq!(verified.registry, registry);
        assert_eq!(verified.pid, 8080);
        assert_eq!(starts.get(), 1, "joining must not start or mutate a unit");
        assert!(service.active_profile_in(Profile::Claude, &data).is_err());
        drops.set("/unknown/drop-in.conf");
        assert!(service.active_profile_in(Profile::Claude, &base).is_err());
        drops.set("");
        let foreign = body.replace(" --claude-service", " --claude-service --launch-stdio");
        fs::write(&unit, foreign).unwrap();
        assert!(service.active_profile_in(Profile::Claude, &base).is_err());
        let previous = body.replace(" --claude-service", "");
        fs::write(&unit, &previous).unwrap();
        assert!(
            service
                .handle_in(&ensure, Some(&proxy), Some(&config), &base)
                .is_err()
        );
        assert_eq!(fs::read_to_string(&unit).unwrap(), previous);
        service
            .handle_in(&Action::Uninstall, None, None, &base)
            .unwrap();
        assert!(!unit.exists());
        assert!(
            registry.is_dir(),
            "uninstall must leave the profile's state alone"
        );
    }

    #[test]
    fn profile_ensure_leaves_unsafe_registry_untouched() {
        for link in [false, true] {
            let root = Scratch::new();
            let base = root.0.join("data");
            let data = base.join("services/claude");
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&data)
                .unwrap();
            let registry = data.join("run");
            let target = if link {
                root.0.join("foreign")
            } else {
                registry.clone()
            };
            fs::DirBuilder::new().mode(0o700).create(&target).unwrap();
            if link {
                symlink(&target, &registry).unwrap();
            } else {
                fs::set_permissions(&target, fs::Permissions::from_mode(0o775)).unwrap();
            }
            let sentinel = target.join("sentinel");
            fs::write(&sentinel, "leave me alone").unwrap();
            let before = fs::symlink_metadata(&registry).unwrap();
            let config_home = root.0.join("config");
            let paths =
                Paths::new(config_home.clone(), fs::metadata(&root.0).unwrap().uid()).unwrap();
            let proxy = root.0.join("proxy");
            let config = root.0.join("proxy.toml");
            fs::write(&proxy, "test binary").unwrap();
            fs::set_permissions(&proxy, fs::Permissions::from_mode(0o700)).unwrap();
            fs::write(&config, "[proxy]\n").unwrap();
            fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
            let mut service = Service {
                paths,
                run: |args: &[&str]| {
                    assert_eq!(args[0], "show", "unsafe registry reached manager mutation");
                    Ok(fake_show(None, false, ""))
                },
            };
            let ensure = Action::Ensure {
                installed_only: false,
                proxy: Some(proxy.clone()),
                profile: Some(Profile::Claude),
            };
            assert!(
                service
                    .handle_in(&ensure, Some(&proxy), Some(&config), &base)
                    .is_err()
            );
            let after = fs::symlink_metadata(&registry).unwrap();
            assert_eq!((after.ino(), after.mode()), (before.ino(), before.mode()));
            assert_eq!(fs::read_to_string(sentinel).unwrap(), "leave me alone");
            assert!(!config_home.exists());
        }
    }

    fn fake_show(path: Option<&Path>, active: bool, dropins: &str) -> String {
        format!(
            "LoadState={}\nActiveState={}\nFragmentPath={}\nDropInPaths={}\nNeedDaemonReload=no\n",
            if path.is_some() {
                "loaded"
            } else {
                "not-found"
            },
            if active { "active" } else { "inactive" },
            path.and_then(Path::to_str).unwrap_or_default(),
            dropins
        )
    }

    #[test]
    fn confusing_systemd_path_characters_are_refused_before_manager_mutation() {
        let root = Scratch::new();
        let paths =
            Paths::new(root.0.join("config"), fs::metadata(&root.0).unwrap().uid()).unwrap();
        let unit = paths.unit.clone();
        let proxy = root.0.join("tokenfold-proxy");
        fs::write(&proxy, "synthetic executable").unwrap();
        fs::set_permissions(&proxy, fs::Permissions::from_mode(0o700)).unwrap();
        let mut service = Service {
            paths,
            run: |args: &[&str]| {
                assert_eq!(args[0], "show");
                Ok(fake_show(None, false, ""))
            },
        };
        for name in [
            "has%i.toml",
            "has$VAR.toml",
            "a\"b.toml",
            "newline\narg.toml",
        ] {
            let config = root.0.join(name);
            fs::write(&config, "[proxy]\n").unwrap();
            assert!(
                service
                    .handle(
                        &Action::Install {
                            proxy: Some(proxy.clone())
                        },
                        Some(&proxy),
                        Some(&config)
                    )
                    .is_err()
            );
            assert!(!unit.exists());
        }
    }
}
