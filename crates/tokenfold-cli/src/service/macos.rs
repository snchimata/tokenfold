use super::{Action, Path, TokenFoldError};
use manager::State;
use plist::Plist;
use std::fs::{self, File};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::time::{Duration, Instant};

mod manager;
mod plist;

const LABEL: &str = "io.github.snchimata.tokenfold";
const FOREIGN: &str = "refusing an untrusted or changed Tokenfold LaunchAgent";

fn problem(reason: &'static str) -> TokenFoldError {
    TokenFoldError::ConfigError(reason.into())
}

#[derive(serde::Serialize)]
struct Status {
    state: &'static str,
    enabled: bool,
}

fn directory(path: &Path, uid: u32) -> Result<File, TokenFoldError> {
    let file = File::from(
        rustix::fs::open(
            path,
            rustix::fs::OFlags::DIRECTORY
                | rustix::fs::OFlags::NOFOLLOW
                | rustix::fs::OFlags::RDONLY
                | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .map_err(|_| problem(FOREIGN))?,
    );
    let meta = file.metadata()?;
    if meta.uid() != uid || meta.mode() & 0o022 != 0 || fs::canonicalize(path)? != path {
        return Err(problem(FOREIGN));
    }
    Ok(file)
}

struct DirectoryLock(File);

impl DirectoryLock {
    fn acquire(library: &Path, uid: u32) -> Result<Self, TokenFoldError> {
        let file = directory(library, uid)?;
        file.try_lock()
            .map_err(|_| problem("cannot lock the user service directory"))?;
        Ok(Self(file))
    }
}

impl Drop for DirectoryLock {
    fn drop(&mut self) {
        // A concurrent fork can retain the descriptor until exec, even with CLOEXEC.
        let _ = self.0.unlock();
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn run(
    action: &Action,
    proxy: Option<&Path>,
    config: Option<&Path>,
    json: bool,
    quiet: bool,
) -> Result<i32, TokenFoldError> {
    use rustix::process::{getegid, geteuid, getgid, getuid};
    let uid = getuid().as_raw();
    if uid == 0
        || uid != geteuid().as_raw()
        || getgid() != getegid()
        || fs::metadata("/dev/console")?.uid() != uid
    {
        return Err(problem("a local, non-root macOS GUI session is required"));
    }
    let home = manager::account_home(uid)?;
    directory(Path::new("/Users"), 0)?;
    directory(&home, uid)?;
    let library = home.join("Library");
    let state = handle(&library, uid, action, proxy, config, manager::invoke)?;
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

fn handle(
    library: &Path,
    uid: u32,
    action: &Action,
    proxy: Option<&Path>,
    config: Option<&Path>,
    mut invoke: impl FnMut(&[&str]) -> Result<(i32, String), TokenFoldError>,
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
    let request = match action {
        Action::Install { .. } | Action::Ensure { .. } => Some(Plist::new(
            proxy.ok_or_else(|| problem("service install requires --proxy"))?,
            config
                .ok_or_else(|| problem("service install requires an explicit trusted --config"))?,
        )?),
        _ => None,
    };
    let domain = format!("gui/{uid}");
    let target = format!("{domain}/{LABEL}");
    let dir = library.join("LaunchAgents");
    let path = dir.join(format!("{LABEL}.plist"));
    let location = path.to_str().ok_or_else(|| problem(FOREIGN))?;
    // Serialize Tokenfold commands even when LaunchAgents does not exist yet.
    let _lock = DirectoryLock::acquire(library, uid)?;
    let read = || {
        if fs::symlink_metadata(&dir).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            return Ok(None);
        }
        directory(&dir, uid)?;
        Plist::read(&path, uid)
    };
    let mut owned = read()?;
    let mut check = |expected: Option<&Plist>, command: Option<(State, &[&str])>| {
        let (code, raw) = invoke(&["print-disabled", &domain])?;
        manager::check_enabled(code, &raw)?;
        let (code, raw) = invoke(&["print", &target])?;
        let state = manager::inspect(
            code,
            &raw,
            uid,
            &path,
            expected.map(|p| (p.args.as_slice(), p.generation.as_str())),
        )?;
        if read()?.as_ref() != expected {
            return Err(problem(FOREIGN));
        }
        if let Some((prior, args)) = command {
            let valid = match args[0] {
                "bootstrap" => state == State::Absent,
                "bootout" => matches!(state, State::Running(_) | State::Idle),
                _ => false,
            };
            if state != prior || !valid || expected.is_none() || invoke(args)?.0 != 0 {
                return Err(problem(
                    "LaunchAgent changed or launchctl refused the operation",
                ));
            }
        }
        Ok(state)
    };
    let mut state = check(owned.as_ref(), None)?;
    if let Some(new) = request {
        new.verify_inputs(uid)?;
        if let Some(old) = &owned {
            if old.args != new.args {
                return Err(problem(
                    "service paths differ; uninstall before reinstalling",
                ));
            }
        } else {
            if matches!(
                action,
                Action::Ensure {
                    installed_only: true,
                    ..
                }
            ) {
                return Err(problem(
                    "service ensure requires an installed, enabled unit",
                ));
            }
            if !dir.try_exists()? {
                fs::DirBuilder::new().mode(0o700).create(&dir)?;
            }
            directory(&dir, uid)?;
            new.install(&path, uid)?;
            owned = read()?;
            if !owned
                .as_ref()
                .is_some_and(|p| p.args == new.args && p.generation == new.generation)
            {
                return Err(problem(FOREIGN));
            }
            state = check(owned.as_ref(), None)?;
        }
    }
    let Some(job) = &owned else {
        if matches!(action, Action::Status | Action::Uninstall) {
            return Ok(Status {
                state: "not_installed",
                enabled: false,
            });
        }
        return Err(problem("install the Tokenfold LaunchAgent first"));
    };
    let start = matches!(
        action,
        Action::Ensure { .. } | Action::Start | Action::Restart
    );
    if matches!(action, Action::Restart | Action::Start) && state != State::Absent {
        job.verify_inputs(uid)?;
    }
    if state == State::Starting && !matches!(action, Action::Status) {
        return Err(problem("LaunchAgent is transitioning; retry shortly"));
    }
    let stop = matches!(action, Action::Stop | Action::Restart | Action::Uninstall)
        || (start && state == State::Idle);
    for (verb, needed) in [
        ("bootout", stop && state != State::Absent),
        ("bootstrap", start && (stop || state == State::Absent)),
    ] {
        if !needed {
            continue;
        }
        if verb == "bootstrap" {
            job.verify_inputs(uid)?;
        }
        check(Some(job), Some((state, &[verb, &domain, location])))?;
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            state = check(Some(job), None)?;
            if matches!(
                (verb, state),
                ("bootstrap", State::Running(_)) | ("bootout", State::Absent)
            ) {
                break;
            }
            if Instant::now() >= deadline {
                return Err(problem(
                    "LaunchAgent did not reach the requested state; inspect service status",
                ));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    if matches!(action, Action::Uninstall) {
        if check(Some(job), None)? != State::Absent {
            return Err(problem(FOREIGN));
        }
        job.remove(&path, uid)?;
        check(None, None)?;
        return Ok(Status {
            state: "not_installed",
            enabled: false,
        });
    }
    Ok(Status {
        state: match state {
            State::Absent => "not_loaded",
            State::Idle => "inactive",
            State::Running(_) => "active",
            State::Starting => "activating",
        },
        enabled: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn managed_lifecycle_checks_disk_and_cached_identity_before_mutation() {
        let uid = tokenfold_core::private_file::effective_uid();
        let library = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("tf-mac-actions-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&library).unwrap();
        let path = library.join("LaunchAgents").join(format!("{LABEL}.plist"));
        let proxy = library.join("test proxy");
        let config = library.join("proxy.toml");
        fs::write(&proxy, b"test").unwrap();
        fs::set_permissions(&proxy, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(&config, b"").unwrap();
        let mut loaded = None::<Plist>;
        let mut calls = Vec::new();
        let domain = format!("gui/{uid}");
        let mut invoke = |args: &[&str]| {
            let output = match args {
                ["print-disabled", d] if *d == domain => "disabled services = {}".to_string(),
                ["print", target] if *target == format!("{domain}/{LABEL}") => {
                    let Some(job) = &loaded else {
                        return Ok((
                            113,
                            format!(
                                "Could not find service \"{LABEL}\" in domain for user gui: {uid}\n"
                            ),
                        ));
                    };
                    format!(
                        "{domain}/{LABEL} = {{\n\tpath = {}\n\ttype = LaunchAgent\n\tstate = running\n\tprogram = {}\n\targuments = {{\n\t\t{}\n\t}}\n\tenvironment = {{\n\t\tTOKENFOLD_SERVICE_ID => {}\n\t}}\n\tdomain = {domain} [123]\n\tpid = 1234\n}}\n",
                        path.display(),
                        job.args[0],
                        job.args.join("\n\t\t"),
                        job.generation
                    )
                }
                [verb, d, p] if *d == domain && Path::new(p) == path => {
                    match *verb {
                        "bootstrap" => {
                            assert!(loaded.is_none());
                            loaded = Some(Plist::read(&path, uid)?.unwrap());
                        }
                        "bootout" => assert!(loaded.take().is_some()),
                        _ => panic!("unexpected mutation"),
                    }
                    calls.push(verb.to_string());
                    String::new()
                }
                _ => panic!("unexpected arguments"),
            };
            Ok((0, output))
        };
        let mut apply = |action: Action| {
            handle(
                &library,
                uid,
                &action,
                action.installation_proxy(),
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
        assert!(!path.parent().unwrap().exists());
        let lock = DirectoryLock::acquire(&library, uid).unwrap();
        let inherited = lock.0.try_clone().unwrap();
        assert!(apply(ensure(false)).is_err());
        drop(lock);
        assert_eq!(apply(Action::Status).unwrap(), ("not_installed", false));
        drop(inherited);
        std::os::unix::fs::symlink(library.join("missing"), path.parent().unwrap()).unwrap();
        assert!(apply(Action::Status).is_err());
        assert!(apply(ensure(false)).is_err());
        fs::remove_file(path.parent().unwrap()).unwrap();
        assert_eq!(
            apply(Action::Install {
                proxy: Some(proxy.clone())
            })
            .unwrap(),
            ("not_loaded", true)
        );
        assert_eq!(apply(Action::Start).unwrap(), ("active", true));
        assert_eq!(apply(ensure(true)).unwrap(), ("active", true));
        assert!(
            apply(Action::Install {
                proxy: Some(config.clone())
            })
            .is_err()
        );
        let backup = library.join("original");
        fs::rename(&path, &backup).unwrap();
        assert!(apply(Action::Uninstall).is_err());
        Plist::new(&proxy, &config)
            .unwrap()
            .install(&path, uid)
            .unwrap();
        assert!(apply(Action::Restart).is_err());
        assert!(apply(Action::Stop).is_err());
        fs::rename(&backup, &path).unwrap();
        assert_eq!(apply(Action::Restart).unwrap(), ("active", true));
        assert_eq!(apply(Action::Stop).unwrap(), ("not_loaded", true));
        assert_eq!(apply(ensure(false)).unwrap(), ("active", true));
        assert_eq!(apply(Action::Uninstall).unwrap(), ("not_installed", false));
        assert_eq!(
            calls,
            [
                "bootstrap",
                "bootout",
                "bootstrap",
                "bootout",
                "bootstrap",
                "bootout"
            ]
        );
        assert!(!path.exists());
        fs::remove_file(proxy).unwrap();
        fs::remove_file(config).unwrap();
        fs::remove_dir(path.parent().unwrap()).unwrap();
        fs::remove_dir(library).unwrap();
    }
}
