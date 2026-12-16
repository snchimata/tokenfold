//! Recognize only an installed CLI, never infer a channel from PATH or the working tree.
use serde_json::Value;
use std::{
    env, fs,
    io::Read,
    path::{Path, PathBuf},
};
use tokenfold_core::safety::parse_unambiguous_json;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Channel {
    Cargo(PathBuf),
    Npm(PathBuf),
    Native(PathBuf),
}

const VERSION: &str = env!("CARGO_PKG_VERSION");

pub(super) fn detect() -> Option<Channel> {
    identify(&env::current_exe().ok()?)
}

fn metadata(path: &Path) -> Option<Vec<u8>> {
    const MAX: u64 = 1024 * 1024;
    let info = path.symlink_metadata().ok()?;
    if !info.is_file() || info.len() > MAX {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MAX + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX).then_some(bytes)
}

fn json(path: &Path) -> Option<Value> {
    parse_unambiguous_json(&metadata(path)?).ok()
}

fn identify(exe: &Path) -> Option<Channel> {
    let suffix = env::consts::EXE_SUFFIX;
    let binary = format!("tokenfold{suffix}");
    if !exe.is_absolute()
        || exe.file_name()? != binary.as_str()
        || !exe.symlink_metadata().ok()?.is_file()
    {
        return None;
    }
    let dir = exe.parent()?;
    let root = dir.parent()?;
    if !dir.symlink_metadata().ok()?.is_dir() || !root.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    if dir.file_name()? == concat!("v", env!("CARGO_PKG_VERSION")) {
        let proxy = dir.join(format!("tokenfold-proxy{suffix}"));
        if root.parent().is_none()
            || !proxy.symlink_metadata().ok()?.is_file()
            || fs::read_dir(dir).ok()?.take(3).count() != 2
        {
            return None;
        }
        #[cfg(unix)]
        rustix::fs::access(&proxy, rustix::fs::Access::EXEC_OK).ok()?;
        return Some(Channel::Native(root.into()));
    }
    if dir.file_name()? != "bin" {
        return None;
    }
    if let Some(manifest) = json(&root.join(".crates2.json")) {
        let mut owners = manifest
            .get("installs")?
            .as_object()?
            .iter()
            .filter(|(_, entry)| {
                entry["bins"]
                    .as_array()
                    .is_some_and(|bins| bins.iter().any(|name| name == binary.as_str()))
            });
        let (package, _) = owners.next()?;
        if owners.next().is_some()
            || package
                != &format!(
                    "tokenfold-cli {VERSION} (registry+https://github.com/rust-lang/crates.io-index)"
                )
        {
            return None;
        }
        return Some(Channel::Cargo(root.into()));
    }
    npm(root).map(Channel::Npm)
}

fn platform() -> Option<String> {
    let os = match env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        "linux" => "linux",
        _ => return None,
    };
    let arch = match env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" if os != "win32" => "arm64",
        _ => return None,
    };
    Some(format!("@tokenfold/cli-{os}-{arch}"))
}

fn npm(package: &Path) -> Option<PathBuf> {
    let name = platform()?;
    if !package.ends_with(&name) {
        return None;
    }
    let dep = json(&package.join("package.json"))?;
    if dep["name"] != name || dep["version"] != VERSION {
        return None;
    }
    let mut modules = package.parent()?.parent()?;
    if modules.ends_with("node_modules/tokenfold/node_modules") {
        modules = modules.parent()?.parent()?;
    }
    if modules.file_name()? != "node_modules" {
        return None;
    }
    let wrapper = modules.join("tokenfold");
    let meta = json(&wrapper.join("package.json"))?;
    if meta["name"] != "tokenfold"
        || meta["version"] != VERSION
        || meta["optionalDependencies"][name.as_str()] != VERSION
    {
        return None;
    }
    // A nested optional binary alone does not distinguish global installs from npx.
    let mut prefix = modules.parent()?;
    if cfg!(windows) {
        let shim = metadata(&prefix.join("tokenfold.cmd"))?;
        if !std::str::from_utf8(&shim)
            .ok()?
            .contains(r"\node_modules\tokenfold\bin\tokenfold.js")
        {
            return None;
        }
    } else {
        if prefix.file_name()? != "lib" {
            return None;
        }
        prefix = prefix.parent()?;
        let link = prefix.join("bin/tokenfold");
        if !link.is_symlink()
            || link.canonicalize().ok()? != wrapper.join("bin/tokenfold.js").canonicalize().ok()?
        {
            return None;
        }
    }
    Some(prefix.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn update_channel_requires_matching_ownership() {
        let root = env::temp_dir().join(format!("tf-channel-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let exe = |dir: &Path| dir.join(format!("tokenfold{}", env::consts::EXE_SUFFIX));
        let bin = root.join("bin");
        fs::create_dir(&bin).unwrap();
        let cli = exe(&bin);
        fs::write(&cli, "fixture").unwrap();
        assert_eq!(identify(&cli), None);
        for (source, recognized) in [
            ("path+file:///local", false),
            (
                "registry+https://github.com/rust-lang/crates.io-index",
                true,
            ),
        ] {
            let owner = format!("tokenfold-cli {VERSION} ({source})");
            fs::write(
                root.join(".crates2.json"),
                json!({"installs":{(owner):{"bins":[cli.file_name().unwrap().to_str().unwrap()]}}})
                    .to_string(),
            )
            .unwrap();
            assert_eq!(
                identify(&cli),
                recognized.then(|| Channel::Cargo(root.clone()))
            );
        }
        fs::remove_file(&cli).unwrap();

        let version = root.join(format!("v{VERSION}"));
        fs::create_dir(&version).unwrap();
        fs::write(exe(&version), "fixture").unwrap();
        assert_eq!(identify(&exe(&version)), None);
        let proxy = version.join(format!("tokenfold-proxy{}", env::consts::EXE_SUFFIX));
        fs::write(&proxy, "fixture").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&proxy, fs::Permissions::from_mode(0o700)).unwrap();
        }
        assert_eq!(
            identify(&exe(&version)),
            Some(Channel::Native(root.clone()))
        );
        fs::write(version.join("other"), "fixture").unwrap();
        assert_eq!(identify(&exe(&version)), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn update_channel_npm_needs_global_launcher_and_matching_dependency() {
        let Some(name) = platform() else { return };
        let root = env::temp_dir().join(format!("tf-npm-channel-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let modules = root.join(if cfg!(windows) {
            "node_modules"
        } else {
            "lib/node_modules"
        });
        let wrapper = modules.join("tokenfold");
        fs::create_dir_all(wrapper.join("bin")).unwrap();
        fs::write(wrapper.join("bin/tokenfold.js"), "fixture").unwrap();
        fs::write(wrapper.join("package.json"),json!({"name":"tokenfold","version":VERSION,"optionalDependencies":{(name.as_str()):VERSION}}).to_string()).unwrap();
        let package = wrapper.join("node_modules").join(&name);
        fs::create_dir_all(package.join("bin")).unwrap();
        let exe = package
            .join("bin")
            .join(format!("tokenfold{}", env::consts::EXE_SUFFIX));
        fs::write(&exe, "fixture").unwrap();
        let manifest = package.join("package.json");
        fs::write(
            &manifest,
            json!({"name":name,"version":VERSION}).to_string(),
        )
        .unwrap();
        assert_eq!(identify(&exe), None);
        #[cfg(unix)]
        {
            fs::create_dir(root.join("bin")).unwrap();
            std::os::unix::fs::symlink(
                wrapper.join("bin/tokenfold.js"),
                root.join("bin/tokenfold"),
            )
            .unwrap();
        }
        #[cfg(windows)]
        fs::write(
            root.join("tokenfold.cmd"),
            r"%dp0%\node_modules\tokenfold\bin\tokenfold.js",
        )
        .unwrap();
        assert_eq!(identify(&exe), Some(Channel::Npm(root.clone())));
        fs::write(
            &manifest,
            json!({"name":name,"version":"0.0.0"}).to_string(),
        )
        .unwrap();
        assert_eq!(identify(&exe), None);
        fs::remove_dir_all(root).unwrap();
    }
}
