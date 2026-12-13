use serde_json::{Value, json};
use std::env;
#[cfg(any(not(unix), test))]
use std::fs;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

const MAX_CONFIG_BYTES: u64 = 256 * 1024;

pub(super) fn doctor_status() -> Value {
    let home = env::var_os("CODEX_HOME");
    let overridden = home.is_some();
    let root = home.map(PathBuf::from).or_else(|| {
        ["HOME", "USERPROFILE"]
            .into_iter()
            .filter_map(env::var_os)
            .map(PathBuf::from)
            .find(|path| path.is_absolute())
            .map(|path| path.join(".codex"))
    });
    let global = root
        .as_ref()
        .filter(|path| path.is_absolute())
        .map_or("unavailable", |dir| {
            crate::agent_config::codex_ownership(&dir.join("config.toml"))
        });
    let config = root
        .filter(|path| path.is_absolute())
        .and_then(|path| read_config(&path).ok());
    let mut result = describe(config.as_ref());
    let project = env::current_dir().ok().map(|dir| dir.join(".codex"));
    let local = project.as_ref().map_or("unavailable", |dir| {
        crate::agent_config::codex_ownership(&dir.join("config.toml"))
    });
    result["installation"] = json!({"global":global,"project":local});
    result["owned"] = [global, local]
        .iter()
        .any(|s| matches!(*s, "managed" | "drift"))
        .into();
    if [global, local].contains(&"drift") {
        result["drift"] = true.into();
    }
    if matches!(local, "managed" | "drift") {
        let project_config = project.and_then(|dir| read_config(&dir).ok());
        let local_settings = describe(project_config.as_ref());
        if local_settings["configured"] == true {
            result["configured"] = true.into();
        }
    }
    result["home_override"] = overridden.into();
    result
}

fn read_config(root: &Path) -> io::Result<toml::Table> {
    match open_config(root) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(toml::Table::new()),
        Err(error) => Err(error),
        Ok(file) => {
            let meta = file.metadata()?;
            if !meta.is_file() || meta.len() > MAX_CONFIG_BYTES {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let mut input = String::new();
            file.take(MAX_CONFIG_BYTES + 1).read_to_string(&mut input)?;
            if input.len() as u64 > MAX_CONFIG_BYTES {
                return Err(io::ErrorKind::InvalidData.into());
            }
            toml::from_str(&input).map_err(|_| io::ErrorKind::InvalidData.into())
        }
    }
}

#[cfg(unix)]
fn open_config(root: &Path) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, open, openat};
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let dir = open(root, flags | OFlags::DIRECTORY, Mode::empty())?;
    Ok(openat(dir, "config.toml", flags, Mode::empty())?.into())
}

#[cfg(not(unix))]
fn open_config(root: &Path) -> io::Result<File> {
    let path = root.join("config.toml");
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use std::path::{Component, Prefix};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        if !matches!(root.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
            || fs::symlink_metadata(root)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || fs::symlink_metadata(&path)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    if !fs::symlink_metadata(&path)?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    options.open(path)
}

fn describe(config: Option<&toml::Table>) -> Value {
    let Some(config) = config else {
        return json!({"status":"unavailable", "configured":false, "owned":false, "drift":false,
            "base_url_override":true, "config_base_url":null, "provider_leftover":null});
    };
    // Launch uses argv and the built-in provider. A similarly named table isn't proof of ownership.
    let provider = config.get("model_provider");
    let selected = provider.and_then(toml::Value::as_str) == Some("tokenfold");
    let leftover = selected
        || config
            .get("model_providers")
            .and_then(|v| v.get("tokenfold"))
            .is_some();
    let ambiguous = config.contains_key("profile")
        || provider.is_some_and(|v| v.as_str() != Some("openai"))
        || config
            .get("model_providers")
            .is_some_and(|v| v.get("openai").is_some());
    let url = config.get("openai_base_url");
    let custom = ambiguous || url.is_some();
    let safe = url
        .filter(|_| !ambiguous)
        .and_then(toml::Value::as_str)
        .and_then(crate::doctor_route::safe_base_url);
    let configured = config
        .get("mcp_servers")
        .and_then(|v| v.get("tokenfold"))
        .is_some_and(|v| {
            v.get("command")
                .and_then(toml::Value::as_str)
                .is_some_and(|command| {
                    command == "tokenfold"
                        || env::current_exe().is_ok_and(|exe| exe == Path::new(command))
                })
                && v.get("enabled")
                    .is_none_or(|enabled| enabled.as_bool() == Some(true))
                && matches!(v.get("args").and_then(toml::Value::as_array).map(Vec::as_slice),
                Some([a,b]) if a.as_str()==Some("mcp") && b.as_str()==Some("serve"))
        });
    json!({
        "status": if leftover {"leftovers"} else if custom {"custom"} else {"default"},
        "configured": configured, "owned": false, "drift": selected,
        "provider_leftover": leftover, "base_url_override": custom, "config_base_url": safe
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_doctor_distinguishes_mcp_from_provider_leftovers_without_echoing_config() {
        let mcp = r#"[mcp_servers.tokenfold]
command = "tokenfold"
args = ["mcp", "serve"]
"#;
        let status = describe(Some(&toml::from_str(mcp).unwrap()));
        assert_eq!(status["configured"], true);
        assert_eq!(status["owned"], false);
        assert_eq!(status["provider_leftover"], false);
        for provider in ["tokenfold", "openai"] {
            let config = format!(
                "model_provider = '{provider}'\n[model_providers.tokenfold]\napi_key = 'private-canary'\n{mcp}"
            );
            let status = describe(Some(&toml::from_str(&config).unwrap()));
            assert_eq!(status["provider_leftover"], true);
            assert_eq!(status["drift"], provider == "tokenfold");
            assert!(!status.to_string().contains("private-canary"));
        }
    }

    #[test]
    fn codex_doctor_does_not_infer_default_or_expose_shadowed_routes() {
        assert_eq!(describe(None)["base_url_override"], true);
        for route in [
            "profile = 'private-canary'",
            "model_provider = 'private-canary'",
        ] {
            let config = format!("{route}\nopenai_base_url = 'http://127.0.0.1:3123/v1'");
            let status = describe(Some(&toml::from_str(&config).unwrap()));
            assert_eq!(status["base_url_override"], true);
            assert!(status["config_base_url"].is_null());
            assert!(!status.to_string().contains("private-canary"));
        }
    }

    #[test]
    fn codex_doctor_rejects_invalid_oversize_and_linked_config_without_writes() {
        let root = env::temp_dir().join(format!("tokenfold-codex-check-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let path = root.join("config.toml");
        assert!(read_config(&root).unwrap().is_empty());
        assert!(!path.exists());
        fs::write(&path, "[").unwrap();
        assert!(read_config(&root).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"[");
        fs::write(&path, vec![b' '; MAX_CONFIG_BYTES as usize + 1]).unwrap();
        assert!(read_config(&root).is_err());
        fs::remove_file(&path).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("missing", &path).unwrap();
            assert!(read_config(&root).is_err());
            fs::remove_file(&path).unwrap();
        }
        fs::remove_dir(root).unwrap();
    }
}
