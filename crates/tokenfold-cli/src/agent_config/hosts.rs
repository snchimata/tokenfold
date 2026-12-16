use super::{Integration, TokenFoldError, config_error, jsonc, regular};
use serde_json::json;
use std::path::Path;

#[derive(PartialEq, Eq)]
pub(crate) struct Host {
    pub(crate) id: &'static str,
    pub(crate) path: &'static str,
    section: &'static str,
    executable: Option<&'static str>,
}

// Keep each path one directory below the project: State checks that parent before writing.
pub(crate) const HOSTS: &[Host] = &[
    Host {
        id: "cursor",
        path: ".cursor/mcp.json",
        section: "mcpServers",
        executable: Some("cursor"),
    },
    Host {
        id: "gemini",
        path: ".gemini/settings.json",
        section: "mcpServers",
        executable: Some("gemini"),
    },
    Host {
        id: "grok-build",
        path: ".grok/config.toml",
        section: "mcp_servers",
        executable: Some("grok"),
    },
    Host {
        id: "kilo",
        path: ".kilo/kilo.jsonc",
        section: "mcp",
        executable: Some("kilo"),
    },
    Host {
        id: "opencode",
        path: ".opencode/opencode.json",
        section: "mcp",
        executable: Some("opencode"),
    },
    Host {
        id: "qwen",
        path: ".qwen/settings.json",
        section: "mcpServers",
        executable: Some("qwen"),
    },
    Host {
        id: "roo",
        path: ".roo/mcp.json",
        section: "mcpServers",
        executable: None,
    },
    Host {
        id: "vscode",
        path: ".vscode/mcp.json",
        section: "servers",
        executable: Some("code"),
    },
    Host {
        id: "zed",
        path: ".zed/settings.json",
        section: "context_servers",
        executable: Some("zed"),
    },
];

pub(crate) fn host(id: &str) -> Option<&'static Host> {
    HOSTS.iter().find(|host| host.id == id)
}

impl Host {
    pub(crate) fn change(&self) -> &'static str {
        match self.section {
            "servers" => "+ servers.tokenfold",
            "context_servers" => "+ context_servers.tokenfold",
            "mcp" => "+ mcp.tokenfold",
            "mcp_servers" => "+ mcp_servers.tokenfold",
            _ => "+ mcpServers.tokenfold",
        }
    }

    pub(super) fn check_alternates(&self, path: &Path) -> Result<(), TokenFoldError> {
        if self.section == "mcp" {
            let parent = path.parent().expect("project settings directory");
            let project = parent.parent().expect("project");
            for ext in ["json", "jsonc"] {
                let file = format!("{}.{ext}", self.id);
                let sibling = parent.join(&file);
                if regular(&project.join(&file))? || (sibling != path && regular(&sibling)?) {
                    return Err(config_error(
                        "another project MCP configuration exists; not shadowing it",
                    ));
                }
            }
        }
        Ok(())
    }

    pub(super) fn insert(
        &self,
        current: Option<&[u8]>,
        executable: &Path,
    ) -> Result<Vec<u8>, TokenFoldError> {
        if self.section == "mcp_servers" {
            // Grok shares Codex's stdio TOML schema, not its hooks or routes.
            return super::codex::insert(
                current.unwrap_or_default(),
                executable,
                true,
                false,
                false,
                false,
            )
            .map_err(|_| {
                config_error("invalid or conflicting Grok MCP configuration; no settings changed")
            });
        }
        let server = match self.section {
            "mcp" => json!({"type":"local","command":["tokenfold","mcp","serve"]}),
            "servers" => {
                json!({"type":"stdio","command":"tokenfold","args":["mcp","serve"],"env":{}})
            }
            _ => json!({"command":"tokenfold","args":["mcp","serve"],"env":{}}),
        };
        // These hosts rewrite unversioned files on first read, breaking byte-exact undo.
        // Never mark an existing user's configuration as migrated.
        let empty: &[u8] = match self.id {
            "opencode" => br#"{"$schema":"https://opencode.ai/config.json"}"#,
            "kilo" => br#"{"$schema":"https://app.kilo.ai/config.json"}"#,
            "qwen" => br#"{"$version":4}"#,
            _ => b"{}",
        };
        jsonc::insert_server(current.unwrap_or(empty), self.section, server)
    }
}

pub(crate) fn detected(
    project: &Path,
    filter: Option<&str>,
) -> Result<Vec<&'static str>, TokenFoldError> {
    let filter = match filter {
        Some("claude") => Some("claude-code"),
        other => other,
    };
    let mut names = Vec::new();
    let mut known = false;
    let builtins = [
        ("claude-code", Integration::Mcp(None), Some("claude")),
        ("codex", Integration::CODEX, Some("codex")),
    ];
    for (id, integration, exe) in builtins.into_iter().chain(
        HOSTS
            .iter()
            .map(|h| (h.id, Integration::Host(h), h.executable)),
    ) {
        if filter.is_some_and(|name| name != id) {
            continue;
        }
        known = true;
        let path = integration.path(project);
        let file = |p: &Path| p.symlink_metadata().is_ok_and(|m| m.is_file());
        let configured = path
            .parent()
            .is_some_and(|p| p.symlink_metadata().is_ok_and(|m| m.is_dir()))
            && file(&path);
        if configured
            || exe.is_some_and(|name| {
                crate::find_on_path(&format!("{name}{}", std::env::consts::EXE_SUFFIX)).is_some()
                    || cfg!(windows) && crate::find_on_path(&format!("{name}.cmd")).is_some()
            })
        {
            names.push(id);
        }
    }
    if !known {
        return Err(config_error("not a supported host"));
    }
    Ok(names)
}
