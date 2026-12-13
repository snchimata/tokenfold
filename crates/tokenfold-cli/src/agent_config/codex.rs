use std::path::Path;

use serde_json::json;
use toml::{Table, Value};

use super::{TokenFoldError, config_error};

const BEGIN: &str = "# BEGIN tokenfold";
const END: &str = "# END tokenfold";

pub(super) fn insert(
    current: &[u8],
    executable: &Path,
    mcp: bool,
    route: bool,
    hook: bool,
    serena: bool,
) -> Result<Vec<u8>, TokenFoldError> {
    let mcp = mcp || serena;
    let conflict = || config_error("invalid or conflicting Codex settings; no settings changed");
    let original = std::str::from_utf8(current).map_err(|_| conflict())?;
    if !(mcp || route || hook) || original.contains(BEGIN) || original.contains(END) {
        return Err(conflict());
    }
    let mut expected = original.parse::<Table>().map_err(|_| conflict())?;
    let mut block = format!("{BEGIN}\n");
    if route {
        if [
            "profile",
            "gateway",
            "chatgpt_base_url",
            "openai_base_url",
            "model_provider",
        ]
        .iter()
        .any(|key| expected.contains_key(*key))
            || expected.get("model_providers").is_some_and(|providers| {
                providers
                    .as_table()
                    .is_none_or(|t| t.contains_key("openai"))
            })
        {
            return Err(conflict());
        }
        for (key, value) in [
            ("model_provider", "openai"),
            ("openai_base_url", "http://127.0.0.1:8787/v1"),
        ] {
            let value = Value::from(value);
            block.push_str(&format!("{key} = {value}\n"));
            expected.insert(key.into(), value);
        }
    }
    let mut set = |table: &str, key: &str, data: serde_json::Value| {
        let section = expected
            .entry(table)
            .or_insert_with(|| Value::Table(Table::new()))
            .as_table_mut()
            .ok_or_else(conflict)?;
        let value = Value::try_from(data).map_err(|_| conflict())?;
        block.push_str(&format!("{table}.{key} = {value}\n"));
        if section.insert(key.into(), value).is_some() {
            return Err(conflict());
        }
        Ok(())
    };
    if hook || mcp {
        let command = executable
            .to_str()
            .filter(|s| {
                executable.is_absolute()
                    && executable.file_name().is_some()
                    && !s.chars().any(char::is_control)
                    && !s.contains("${")
            })
            .ok_or_else(|| config_error("Codex requires a plain absolute executable path"))?;
        if mcp {
            set(
                "mcp_servers",
                "tokenfold",
                json!({"command":command, "args":["mcp", "serve"]}),
            )?;
        }
        if serena {
            set(
                "mcp_servers",
                "serena",
                json!({
                    "command":"serena",
                    "args":["start-mcp-server", "--context", "codex", "--project-from-cwd"],
                    "startup_timeout_sec":15
                }),
            )?;
        }
        if hook {
            if !cfg!(target_os = "linux") {
                return Err(config_error(
                    "Codex startup hooks require the Linux user service",
                ));
            }
            let quote = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
            let proxy = executable.with_file_name("tokenfold-proxy");
            let command = format!(
                r#"{} service ensure --quiet --installed-only --proxy {} --config "$HOME/.config/tokenfold/tokenfold.toml" </dev/null"#,
                quote(command),
                quote(proxy.to_str().ok_or_else(conflict)?)
            );
            set(
                "hooks",
                "SessionStart",
                json!([{"hooks":[{"type":"command","command":command}]}]),
            )?;
        }
    }
    block.push_str(END);
    block.push('\n');
    block.push_str(original);
    // A root dotted key can also collide with a later explicit TOML table.
    if block.parse::<Table>().map_err(|_| conflict())? != expected {
        return Err(conflict());
    }
    Ok(block.into_bytes())
}

// Codex writes this stanza on user approval. It can land inside the fence or
// after existing root keys. Never accept drift in any other byte, even comments.
pub(super) fn approved_install(path: &Path, bytes: &[u8], expected: &str) -> bool {
    let (Ok(text), Some(path)) = (std::str::from_utf8(bytes), path.to_str()) else {
        return false;
    };
    let Some((block, _)) = text.split_once(END) else {
        return false;
    };
    if !block
        .lines()
        .any(|line| line.starts_with("hooks.SessionStart = "))
    {
        return false;
    }
    let key = format!("{path}:session_start:0:0");
    let prefix = format!(
        "\n[hooks.state.{}]\ntrusted_hash = \"sha256:",
        serde_json::to_string(&key).expect("string")
    );
    let Some((before, rest)) = text.split_once(&prefix) else {
        return false;
    };
    let Some((hash, after)) = rest.split_once("\"\n") else {
        return false;
    };
    if !before.ends_with('\n') || !tokenfold_core::features::is_digest(hash) {
        return false;
    }
    let mut original = before.as_bytes().to_vec();
    original.extend_from_slice(after.as_bytes());
    super::hex_sha256(&original) == expected
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_unrelated_project_bytes_and_quotes_the_executable() {
        let path = std::env::current_exe()
            .unwrap()
            .with_file_name("tokenfold 'quoted'");
        let old = b"# user\r\n[mcp_servers.other]\r\ncommand='untouched'";
        let result = insert(old, &path, true, true, false, false).unwrap();
        assert!(result.ends_with(old));
        let text = std::str::from_utf8(&result).unwrap();
        assert!(text.starts_with(BEGIN));
        assert!(text.contains(END));
        let doc = text.parse::<Table>().unwrap();
        assert_eq!(
            doc["mcp_servers"]["tokenfold"]["command"].as_str(),
            path.to_str()
        );
        assert_eq!(
            doc["openai_base_url"].as_str(),
            Some("http://127.0.0.1:8787/v1")
        );
        assert!(insert(&result, &path, true, false, false, false).is_err());
    }

    #[test]
    fn companion_is_opt_in_and_never_replaces_a_foreign_serena() {
        let path = std::env::current_exe().unwrap();
        let old = b"# custom\n[mcp_servers.other]\ncommand='unchanged'";
        let installed = insert(old, &path, false, false, false, true).unwrap();
        assert!(installed.ends_with(old));
        let doc = std::str::from_utf8(&installed)
            .unwrap()
            .parse::<Table>()
            .unwrap();
        assert_eq!(
            doc["mcp_servers"]["tokenfold"]["command"].as_str(),
            path.to_str()
        );
        let serena = &doc["mcp_servers"]["serena"];
        assert_eq!(serena["command"].as_str(), Some("serena"));
        assert_eq!(
            serena["args"],
            Value::try_from([
                "start-mcp-server",
                "--context",
                "codex",
                "--project-from-cwd"
            ])
            .unwrap()
        );

        let foreign = b"[mcp_servers.'serena']\ncommand='private'";
        assert!(insert(foreign, &path, true, false, false, true).is_err());
        let plain = insert(foreign, &path, true, false, false, false).unwrap();
        assert!(plain.ends_with(foreign));
    }

    #[test]
    fn refuses_foreign_keys_and_partial_fences_without_echoing_input() {
        let path = std::env::current_exe().unwrap();
        for old in [
            "# END tokenfold",
            "# BEGIN tokenfold",
            "[mcp_servers.'tokenfold']",
            "mcp_servers = false",
            "model_provider='private'",
            "profile='private'",
            "openai_base_url='private'",
            "[model_providers.openai]",
            "[broken",
        ] {
            let err = insert(old.as_bytes(), &path, true, true, false, false).unwrap_err();
            assert!(!err.to_string().contains("private"));
        }
        assert!(insert(b"", Path::new("relative"), true, false, false, false).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn hook_uses_only_the_installed_service_and_quotes_both_paths() {
        let path = Path::new("/a'b/cli");
        let bytes = insert(b"", path, false, false, true, false).unwrap();
        let doc = std::str::from_utf8(&bytes)
            .unwrap()
            .parse::<Table>()
            .unwrap();
        let command = doc["hooks"]["SessionStart"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        assert_eq!(
            command,
            r#"'/a'\''b/cli' service ensure --quiet --installed-only --proxy '/a'\''b/tokenfold-proxy' --config "$HOME/.config/tokenfold/tokenfold.toml" </dev/null"#
        );
        assert!(insert(b"hooks.SessionStart=[]", path, false, false, true, false).is_err());
    }
}
