use super::*;

const HOOK: Integration = Integration::ClaudeOutputHook;
const ROUTE_MANIFEST: &str = "route.json";

// A crashed launcher may have left temporary settings. Never let hook installation
// adopt those bytes as its permanent original.
pub(super) fn check_hook(integration: Integration, state: &State) -> Result<(), TokenFoldError> {
    if integration == HOOK && regular(&state.dir.join(ROUTE_MANIFEST))? {
        return Err(config_error(
            "recover Claude settings with launch claude --project-settings before changing hooks",
        ));
    }
    Ok(())
}

pub(crate) struct ProjectRoute {
    path: PathBuf,
    state: State,
    _lock: File,
    active: bool,
}

impl ProjectRoute {
    pub(crate) fn install(project: &Path, base: &str) -> Result<Self, TokenFoldError> {
        let path = HOOK.path(project);
        let state = State::for_path(&path, HOOK)?;
        Self::begin(path, state, base)
    }

    fn begin(path: PathBuf, mut state: State, base: &str) -> Result<Self, TokenFoldError> {
        // Share the hook's lifetime lock, not its backup or ownership manifest.
        state.manifest = state.dir.join(ROUTE_MANIFEST);
        state.backup = state.dir.join("route-original");
        state.stage = path.with_extension("json.tokenfold-route-stage");
        check_settings_paths(&path, &state.stage)?;
        let lock = state.lock()?;
        uninstall_locked(&path, HOOK, &state)?;
        let current = read(&path)?;
        let installed = jsonc::insert_route(current.as_deref().unwrap_or(b"{}"), base)?;
        if installed.len() as u64 > MAX_FILE {
            return Err(config_error(
                "routed Claude settings would exceed the size limit",
            ));
        }
        let route = Self {
            path,
            state,
            _lock: lock,
            active: true,
        };
        install_locked(
            &route.path,
            HOOK,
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
                "Claude route journal missing; not changing settings",
            ));
        }
        uninstall_locked(&self.path, HOOK, &self.state)?;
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

    #[test]
    fn route_recovers_after_interruption_and_preserves_hook_state_and_edits() {
        let project = std::env::temp_dir().join(format!("tf-project-route-{}", std::process::id()));
        fs::create_dir(&project).unwrap();
        let path = HOOK.path(&project);
        let data = project.join("data");
        let state = || State {
            dir: data.clone(),
            manifest: data.join("install.json"),
            backup: data.join("original"),
            stage: path.with_extension("json.tokenfold-stage"),
        };
        let start = |base| ProjectRoute::begin(path.clone(), state(), base);
        let first = "http://127.0.0.1:31001";
        let second = "http://127.0.0.1:31002";
        let route = start(first).unwrap();
        assert!(state().lock().is_err());
        assert!(check_hook(HOOK, &state()).is_err());
        drop(route);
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
