use super::*;

const HOOK: Integration<'static> = Integration::ClaudeOutputHook;
const ROUTE_MANIFEST: &str = "route.json";

// A crashed launcher may have left temporary settings. Never let hook installation
// adopt those bytes as its permanent original.
pub(super) fn check_hook(integration: Integration, state: &State) -> Result<(), TokenFoldError> {
    if (integration == HOOK || integration.vscode()) && regular(&state.dir.join(ROUTE_MANIFEST))? {
        return Err(config_error(
            "recover Claude settings with launch claude --project-settings before changing persistent settings",
        ));
    }
    Ok(())
}

pub(crate) struct ProjectRoute {
    path: PathBuf,
    integration: Integration<'static>,
    state: State,
    _lock: ConfigLock,
    active: bool,
}

impl ProjectRoute {
    pub(crate) fn install(project: &Path, base: &str) -> Result<Self, TokenFoldError> {
        Self::start(project, HOOK, base)
    }

    pub(crate) fn opencode(project: &Path, config: &str) -> Result<Self, TokenFoldError> {
        Self::start(project, Integration::OpenCodeRoute, config)
    }

    pub(crate) fn omp(root: &Path, config: &str) -> Result<Self, TokenFoldError> {
        if !root.is_absolute() {
            return Err(config_error("OMP requires an absolute Tokenfold data root"));
        }
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(root)?;
        Self::start(root, Integration::OmpRoute, config)
    }

    fn start(
        project: &Path,
        integration: Integration<'static>,
        value: &str,
    ) -> Result<Self, TokenFoldError> {
        let path = integration.path(project);
        let state = State::for_path(&path, integration)?;
        Self::begin(path, state, integration, value)
    }

    fn begin(
        path: PathBuf,
        mut state: State,
        integration: Integration<'static>,
        value: &str,
    ) -> Result<Self, TokenFoldError> {
        // Use the settings path's lock but keep temporary and persistent journals separate.
        state.manifest = state.dir.join(ROUTE_MANIFEST);
        state.backup = state.dir.join("route-original");
        state.stage = path.with_extension("json.tokenfold-route-stage");
        check_settings_paths(&path, &state.stage)?;
        let lock = state.lock()?;
        uninstall_locked(&path, integration, &state)?;
        let current = read(&path)?;
        let installed = match integration {
            HOOK => jsonc::insert_route(current.as_deref().unwrap_or(b"{}"), value)?,
            Integration::OpenCodeRoute | Integration::OmpRoute => value.as_bytes().to_vec(),
            _ => return Err(config_error("unsupported project route")),
        };
        if installed.len() as u64 > MAX_FILE {
            return Err(config_error(
                "routed agent settings would exceed the size limit",
            ));
        }
        let route = Self {
            path,
            integration,
            state,
            _lock: lock,
            active: true,
        };
        install_locked(
            &route.path,
            integration,
            &route.state,
            false,
            current,
            None,
            installed,
        )?;
        Ok(route)
    }

    pub(crate) fn restore(mut self) -> Result<(), TokenFoldError> {
        self.active = false;
        self.recover()
    }

    fn recover(&self) -> Result<(), TokenFoldError> {
        if !regular(&self.state.manifest)? {
            return Err(config_error(
                "agent route journal missing; not changing settings",
            ));
        }
        uninstall_locked(&self.path, self.integration, &self.state)?;
        Ok(())
    }
}

impl Drop for ProjectRoute {
    fn drop(&mut self) {
        if self.active {
            let _ = self.recover();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(data: &Path, path: &Path) -> State {
        State {
            dir: data.to_owned(),
            manifest: data.join("install.json"),
            backup: data.join("original"),
            stage: path.with_extension("json.tokenfold-stage"),
        }
    }

    #[test]
    fn opencode_recovers_bytes_and_refuses_concurrent_changes() {
        let project =
            std::env::temp_dir().join(format!("tf-opencode-route-{}", std::process::id()));
        fs::create_dir(&project).unwrap();
        let integration = Integration::OpenCodeRoute;
        let path = integration.path(&project);
        let start = |config| {
            let state = fixture(&project.join("data"), &path);
            ProjectRoute::begin(path.clone(), state, integration, config)
        };
        let first = r#"{"model":"first"}"#;
        let second = r#"{"model":"second"}"#;
        let active = start(first).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), first);
        assert!(start(second).is_err());
        drop(active);
        assert!(!path.exists());

        let original = b"{  \"previous\" : true }\r\n";
        fs::write(&path, original).unwrap();
        let mut interrupted = start(first).unwrap();
        interrupted.active = false;
        drop(interrupted);
        let next = start(second).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), second);
        next.restore().unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);

        #[cfg(unix)]
        {
            let target = project.join("other");
            fs::rename(&path, &target).unwrap();
            std::os::unix::fs::symlink(&target, &path).unwrap();
            assert!(start(first).is_err());
            assert_eq!(fs::read(&target).unwrap(), original);
            fs::remove_file(&path).unwrap();
            fs::rename(target, &path).unwrap();
        }

        let route = start(first).unwrap();
        fs::write(&path, b"user changes").unwrap();
        assert!(route.restore().is_err());
        assert!(start(second).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"user changes");
        fs::remove_dir_all(project).unwrap();
    }

    #[test]
    fn route_recovers_after_interruption_and_preserves_hook_state_and_edits() {
        let project = std::env::temp_dir().join(format!("tf-project-route-{}", std::process::id()));
        fs::create_dir(&project).unwrap();
        let path = HOOK.path(&project);
        let data = project.join("data");
        let state = || fixture(&data, &path);
        let start = |base| ProjectRoute::begin(path.clone(), state(), HOOK, base);
        let first = "http://127.0.0.1:31001";
        let second = "http://127.0.0.1:31002";
        let route = start(first).unwrap();
        #[cfg(unix)]
        let inherited = route._lock.0.try_clone().unwrap();
        assert!(state().lock().is_err());
        assert!(check_hook(HOOK, &state()).is_err());
        drop(route);
        #[cfg(unix)]
        {
            let _reacquired = state().lock().unwrap();
            drop(inherited);
        }
        assert!(!path.exists());

        let original = b"{ \"env\": {\"KEEP\": \"yes\"} }\r\n";
        fs::write(&path, original).unwrap();
        fs::write(state().backup, b"before hook").unwrap();
        fs::write(state().manifest, b"hook journal").unwrap();
        let mut interrupted = start(first).unwrap();
        interrupted.active = false;
        drop(interrupted);
        assert!(fs::read_to_string(&path).unwrap().contains(first));
        let route = start(second).unwrap();
        assert!(fs::read_to_string(&path).unwrap().contains(second));
        route.restore().unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(fs::read(state().backup).unwrap(), b"before hook");
        assert_eq!(fs::read(state().manifest).unwrap(), b"hook journal");
        check_hook(HOOK, &state()).unwrap();

        let route = start(first).unwrap();
        let backup = route.state.backup.clone();
        fs::write(&path, b"{ }").unwrap();
        assert!(route.restore().is_err());
        assert!(start(second).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"{ }");
        assert_eq!(fs::read(backup).unwrap(), original);
        fs::remove_dir_all(project).unwrap();
    }
}
