use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::{Action, Runtime};
use serde_json::{Value, json};
use tokenfold_core::TokenFoldError;
use tokenfold_core::features::is_digest;

const NAME: &str = "tokenfold-proxy";
const DATA: &str = "tokenfold-data";
const LABEL: &str = "io.tokenfold.service";
const OWNER: &str = "io.tokenfold.service=v1";
const TOKEN: &str = "TOKENFOLD_PROXY_TOKEN";
const UPSTREAM: &str = "TOKENFOLD_PROXY_UPSTREAM";
const FOREIGN: &str = "refusing to manage a foreign or modified Tokenfold container or volume";

fn problem(reason: &'static str) -> TokenFoldError {
    TokenFoldError::ConfigError(reason.into())
}

struct Settings {
    image: String,
    token: String,
    upstream: String,
}

impl Settings {
    fn read() -> Result<Self, TokenFoldError> {
        let image = env::var("TOKENFOLD_IMAGE").unwrap_or_default();
        if !image.strip_prefix("sha256:").is_some_and(is_digest) {
            return Err(problem(
                "set TOKENFOLD_IMAGE to a verified local sha256: image ID",
            ));
        }
        let token = env::var(TOKEN).unwrap_or_default();
        if !(1..=1024).contains(&token.len()) || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(problem(
                "set TOKENFOLD_PROXY_TOKEN to 1-1024 visible ASCII characters",
            ));
        }
        let upstream = env::var(UPSTREAM).unwrap_or_default();
        if !upstream.starts_with("https://") || crate::launch::upstream(&upstream).is_err() {
            return Err(problem(
                "set TOKENFOLD_PROXY_UPSTREAM to a credential-free HTTPS origin",
            ));
        }
        Ok(Self {
            image,
            token,
            upstream,
        })
    }

    fn matches(&self, container: &Value) -> bool {
        let Some(image) = container["Image"].as_str() else {
            return false;
        };
        let Some(vars) = container["Config"]["Env"].as_array() else {
            return false;
        };
        image.strip_prefix("sha256:").unwrap_or(image) == &self.image[7..]
            && [(TOKEN, &self.token), (UPSTREAM, &self.upstream)]
                .iter()
                .all(|(name, expected)| {
                    vars.iter()
                        .filter_map(|v| v.as_str()?.split_once('='))
                        .filter(|(key, _)| key == name)
                        .map(|(_, value)| value)
                        .eq([expected.as_str()])
                })
    }
}

struct Container {
    id: String,
    state: String,
}

struct Engine {
    executable: PathBuf,
    flags: &'static [&'static str],
}

impl Engine {
    fn local(runtime: Runtime, name: &str) -> Result<Self, TokenFoldError> {
        if [
            "DOCKER_HOST",
            "DOCKER_CONTEXT",
            "CONTAINER_HOST",
            "CONTAINER_CONNECTION",
        ]
        .iter()
        .any(|key| env::var_os(key).is_some())
        {
            return Err(problem(
                "container service management requires the default local engine",
            ));
        }
        let file = format!("{name}{}", env::consts::EXE_SUFFIX);
        let executable = env::split_paths(&env::var_os("PATH").unwrap_or_default())
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join(&file))
            .find(|path| crate::tools::executable(path))
            .ok_or_else(|| problem("container runtime not found on absolute PATH"))?;
        let flags: &[&str] = match runtime {
            Runtime::Docker => &["--context", "default"],
            Runtime::Podman if cfg!(target_os = "linux") => &["--remote=false"],
            Runtime::Podman => return Err(problem("Podman services require native Linux Podman")),
        };
        Ok(Self { executable, flags })
    }

    fn call(&self, args: &[&str]) -> Result<String, TokenFoldError> {
        // Inspect output and engine diagnostics can contain the proxy token.
        let mut cmd = Command::new(&self.executable);
        cmd.args(self.flags).args(args).stdin(Stdio::null());
        if !args.starts_with(&["container", "create"]) {
            cmd.env_remove(TOKEN);
        }
        let output = cmd.output()?;
        if !output.status.success() {
            return Err(problem("local container runtime command failed"));
        }
        String::from_utf8(output.stdout).map_err(|_| problem("invalid container runtime response"))
    }

    fn inspect(&self, kind: &str, name: &str) -> Result<Value, TokenFoldError> {
        let output = self.call(&[kind, "inspect", name])?;
        let [value]: [Value; 1] = serde_json::from_str(&output).map_err(|_| problem(FOREIGN))?;
        Ok(value)
    }

    fn prepare_volume(&self) -> Result<(), TokenFoldError> {
        if !self
            .call(&["volume", "ls", "--format", "{{.Name}}"])?
            .lines()
            .any(|n| n == DATA)
        {
            self.call(&["volume", "create", "--label", OWNER, DATA])?;
        }
        self.verify_volume()
    }

    fn verify_volume(&self) -> Result<(), TokenFoldError> {
        let volume = self.inspect("volume", DATA)?;
        if volume["Name"] != DATA
            || volume["Labels"][LABEL] != "v1"
            || volume["Driver"] != "local"
            || !(volume["Options"].is_null() || volume["Options"] == json!({}))
        {
            return Err(problem(FOREIGN));
        }
        Ok(())
    }

    fn read(&self, settings: Option<&Settings>) -> Result<Container, TokenFoldError> {
        let info = self.inspect("container", NAME)?;
        let host = &info["HostConfig"];
        let mounts = &info["Mounts"];
        let id = info["Id"]
            .as_str()
            .filter(|id| is_digest(id))
            .ok_or_else(|| problem(FOREIGN))?;
        if !matches!(
            info["Name"].as_str(),
            Some("tokenfold-proxy" | "/tokenfold-proxy")
        ) || info["Config"]["Labels"][LABEL] != "v1"
            || host["ReadonlyRootfs"] != true
            || host["PortBindings"]
                != json!({"8787/tcp":[{"HostIp":"127.0.0.1","HostPort":"8787"}]})
            || mounts.as_array().map(Vec::len) != Some(1)
            || mounts[0]["Type"] != "volume"
            || mounts[0]["Name"] != DATA
            || mounts[0]["Destination"] != "/data"
        {
            return Err(problem(FOREIGN));
        }
        if settings.is_some_and(|s| !s.matches(&info)) {
            return Err(problem(
                "container differs from requested settings; uninstall before reinstalling",
            ));
        }
        let state = match info["State"]["Status"].as_str() {
            Some(
                state @ ("configured" | "created" | "running" | "exited" | "stopped" | "restarting"
                | "paused" | "dead" | "removing"),
            ) => state,
            _ => return Err(problem("unknown container state")),
        };
        Ok(Container {
            id: id.to_owned(),
            state: state.to_owned(),
        })
    }

    fn handle(&self, action: &Action) -> Result<String, TokenFoldError> {
        let settings = matches!(action, Action::Install { .. } | Action::Ensure { .. })
            .then(Settings::read)
            .transpose()?;
        let exists = self
            .call(&["container", "ls", "--all", "--format", "{{.Names}}"])?
            .lines()
            .any(|n| n == NAME);
        let created = if !exists {
            if matches!(action, Action::Status | Action::Uninstall) {
                return Ok("not-installed".into());
            }
            let Some(s) = settings.as_ref().filter(|_| {
                !matches!(
                    action,
                    Action::Ensure {
                        installed_only: true,
                        ..
                    }
                )
            }) else {
                return Err(problem("container service is not installed"));
            };
            self.prepare_volume()?;
            Some(self.call(&[
                "container",
                "create",
                "--name",
                NAME,
                "--pull=never",
                "--label",
                OWNER,
                "--restart=on-failure",
                "--read-only",
                "--publish",
                "127.0.0.1:8787:8787",
                "--mount",
                "type=volume,source=tokenfold-data,destination=/data",
                "--env",
                TOKEN,
                "--env",
                UPSTREAM,
                &s.image,
            ])?)
        } else {
            None
        };
        let Container { id, state } = self.read(settings.as_ref())?;
        if created.is_some_and(|result| result.trim() != id) {
            return Err(problem(FOREIGN));
        }
        // A matching container label alone does not establish ownership of its data.
        if exists
            && matches!(
                action,
                Action::Install { .. } | Action::Ensure { .. } | Action::Start | Action::Restart
            )
        {
            self.verify_volume()?;
        }
        let operation = match action {
            Action::Status | Action::Install { .. } => return Ok(state),
            Action::Ensure { .. } if state == "running" => return Ok(state),
            Action::Ensure { .. } | Action::Start => "start",
            Action::Restart => "restart",
            Action::Stop => "stop",
            Action::Uninstall => {
                if matches!(state.as_str(), "running" | "restarting") {
                    self.call(&["container", "stop", &id])?;
                }
                self.call(&["container", "rm", &id])?;
                return Ok("not-installed".into());
            }
        };
        self.call(&["container", operation, &id])?;
        let after = self.read(settings.as_ref())?;
        if after.id != id {
            return Err(problem(FOREIGN));
        }
        Ok(after.state)
    }
}

pub(super) fn run(
    action: &Action,
    runtime: Runtime,
    config: Option<&Path>,
    json: bool,
    quiet: bool,
) -> Result<i32, TokenFoldError> {
    if action.installation_proxy().is_some()
        || config.is_some()
        || matches!(
            action,
            Action::Ensure {
                profile: Some(_),
                ..
            }
        )
    {
        return Err(problem(
            "container services do not accept --proxy, --config or --profile",
        ));
    }
    let name = match runtime {
        Runtime::Docker => "docker",
        Runtime::Podman => "podman",
    };
    let state = Engine::local(runtime, name)?.handle(action)?;
    if json {
        println!(
            "{}",
            crate::json_pretty(&json!({"runtime":name,"state":state}))?
        );
    } else if !quiet || !matches!(action, Action::Ensure { .. }) {
        println!("Tokenfold {name} service: {state}");
    }
    Ok(0)
}
