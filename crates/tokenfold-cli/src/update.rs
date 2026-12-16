//! Explicit updates only. Package managers own network access and installation.
mod channel;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use channel::Channel;
use semver::Version;
use tokenfold_core::TokenFoldError;

#[derive(clap::Args)]
pub(super) struct Options {
    /// Query the install channel for a stable version, without installing.
    #[arg(long, conflicts_with_all = ["dry_run", "yes"])]
    check: bool,
    /// Show the local plan without executing anything (default).
    #[arg(long, conflicts_with = "yes")]
    dry_run: bool,
    /// Query and install a newer stable release using the detected channel.
    #[arg(long)]
    yes: bool,
    /// Trusted absolute installer path for a paired native installation.
    #[arg(long, value_name = "FILE")]
    installer: Option<PathBuf>,
}

fn error(message: &str) -> TokenFoldError {
    TokenFoldError::ConfigError(message.into())
}

fn tool(name: &str) -> Result<Command, TokenFoldError> {
    let dirs = std::env::var_os("PATH").unwrap_or_default();
    let search = std::env::split_paths(&dirs)
        .filter(|p| p.is_absolute())
        .collect::<Vec<_>>();
    let clean = std::env::join_paths(&search).map_err(|_| error("invalid update PATH"))?;
    let binary = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let path = search
        .into_iter()
        .find_map(|dir| {
            let path = dir.join(&binary);
            crate::tools::executable(&path).then_some(path)
        })
        .ok_or_else(|| error(&format!("{name} not found on an absolute PATH entry")))?;
    let mut cmd = Command::new(&path);
    // Do not pick up a checkout's Cargo/npm settings or relative PATH entries.
    cmd.current_dir(
        path.ancestors()
            .filter(|p| p.is_absolute())
            .last()
            .expect("absolute path"),
    )
    .env("PATH", clean)
    .env_remove("BASH_ENV")
    .env_remove("ENV")
    .env("GH_PROMPT_DISABLED", "1")
    .env("GH_NO_UPDATE_NOTIFIER", "1")
    .stdin(Stdio::null());
    Ok(cmd)
}

#[cfg(windows)]
fn npm() -> Result<Command, TokenFoldError> {
    // Use Node directly; never interpolate paths into a cmd.exe command line.
    let mut node = tool("node")?;
    let script = Path::new(node.get_program())
        .with_file_name("node_modules")
        .join("npm/bin/npm-cli.js");
    if !script.is_file() {
        return Err(error("npm not found alongside Node"));
    }
    node.arg(script);
    Ok(node)
}

#[cfg(not(windows))]
fn npm() -> Result<Command, TokenFoldError> {
    tool("npm")
}

fn stable(raw: &str) -> Option<Version> {
    let v = Version::parse(raw).ok()?;
    (v.pre.is_empty() && v.build.is_empty() && raw.len() <= 79).then_some(v)
}

impl Channel {
    fn name(&self) -> &'static str {
        match self {
            Self::Cargo(_) => "cargo",
            Self::Npm(_) => "npm",
            Self::Native(_) => "native",
        }
    }

    fn latest(&self) -> Result<Version, TokenFoldError> {
        let mut cmd = match self {
            Self::Cargo(_) => {
                let mut c = tool("cargo")?;
                c.args([
                    "search",
                    "tokenfold-cli",
                    "--registry",
                    "crates-io",
                    "--limit",
                    "10",
                    "--color",
                    "never",
                ]);
                c
            }
            Self::Npm(_) => {
                let mut c = npm()?;
                c.args([
                    "view",
                    "tokenfold@latest",
                    "version",
                    "--json",
                    "--ignore-scripts",
                ]);
                c
            }
            Self::Native(_) => {
                let mut c = tool("gh")?;
                c.args([
                    "release",
                    "view",
                    "--repo",
                    "github.com/snchimata/tokenfold",
                    "--json",
                    "tagName",
                    "--jq",
                    ".tagName",
                ]);
                c
            }
        };
        let output = cmd.stderr(Stdio::null()).output()?;
        if !output.status.success() || output.stdout.len() > 64 * 1024 {
            return Err(error("update check failed; nothing installed"));
        }
        let raw = std::str::from_utf8(&output.stdout)
            .unwrap_or_default()
            .trim();
        let version = match self {
            Self::Cargo(_) => raw.lines().find_map(|line| {
                let (name, rest) = line.split_once('=')?;
                if name.trim() != "tokenfold-cli" {
                    return None;
                }
                let (number, tail) = rest.trim_start().strip_prefix('"')?.split_once('"')?;
                if !(tail.trim().is_empty() || tail.trim_start().starts_with('#')) {
                    return None;
                }
                stable(number)
            }),
            Self::Npm(_) => serde_json::from_str::<String>(raw)
                .ok()
                .and_then(|s| stable(&s)),
            Self::Native(_) => raw.strip_prefix('v').and_then(stable),
        };
        version.ok_or_else(|| error("channel did not return a stable Tokenfold version"))
    }

    fn install(&self, version: &Version, installer: Option<&Path>) -> Result<(), TokenFoldError> {
        let mut cmd = match self {
            Self::Cargo(root) => {
                let mut c = tool("cargo")?;
                c.args([
                    "install",
                    "tokenfold-cli",
                    "--registry",
                    "crates-io",
                    "--locked",
                    "--version",
                ])
                .arg(format!("={version}"))
                .arg("--root")
                .arg(root);
                c
            }
            Self::Npm(prefix) => {
                let mut c = npm()?;
                c.args(["install", "--global", "--ignore-scripts", "--prefix"])
                    .arg(prefix)
                    .arg(format!("tokenfold@{version}"));
                c
            }
            Self::Native(root) => {
                let script = installer.ok_or_else(|| error("missing trusted installer"))?;
                #[cfg(windows)]
                let mut c = {
                    let mut c = tool("powershell")?;
                    c.args(["-NoProfile", "-NonInteractive", "-File"]);
                    c
                };
                #[cfg(not(windows))]
                let mut c = tool("bash")?;
                c.arg(script).arg(format!("v{version}")).arg(root);
                c
            }
        };
        if !cmd
            .stdout(Stdio::from(std::io::stderr()))
            .status()?
            .success()
        {
            return Err(error("update command failed; verify installed versions"));
        }
        Ok(())
    }
}

pub(super) fn run(options: Options, json: bool) -> Result<i32, TokenFoldError> {
    let channel = channel::detect()
        .ok_or_else(|| error("unknown CLI installation; use the original install method"))?;
    if options.installer.is_some() && !matches!(channel, Channel::Native(_)) {
        return Err(error("--installer is only for native installations"));
    }
    if options.yes
        && matches!(channel, Channel::Native(_))
        && !options
            .installer
            .as_deref()
            .is_some_and(|p| p.is_absolute() && p.symlink_metadata().is_ok_and(|m| m.is_file()))
    {
        return Err(error(
            "native update requires --installer with a trusted absolute script path",
        ));
    }
    let current = Version::parse(env!("CARGO_PKG_VERSION")).expect("Cargo package version");
    let latest = (options.check || options.yes)
        .then(|| channel.latest())
        .transpose()?;
    let status = match latest.as_ref() {
        None => "dry_run",
        Some(v) if v <= &current => "no_upgrade",
        Some(_) if !options.yes => "available",
        Some(v) => {
            channel.install(v, options.installer.as_deref())?;
            "installed"
        }
    };
    let name = channel.name();
    let plan = match channel {
        Channel::Cargo(_) => "cargo install tokenfold-cli --locked (detected Cargo root)",
        Channel::Npm(_) => "npm install --global tokenfold (detected global prefix)",
        Channel::Native(_) => {
            "gh release view, then supply --installer for a side-by-side installation"
        }
    };
    if json {
        println!(
            "{}",
            serde_json::json!({"channel":name,"plan":plan,"current":current.to_string(),"latest":latest.map(|v|v.to_string()),"status":status})
        );
    } else {
        println!(
            "tokenfold {current} ({name}): {status}{}",
            latest.map(|v| format!("; latest {v}")).unwrap_or_default()
        );
        if status == "dry_run" {
            println!(
                "{plan}. Use --check to query this channel; --yes to install a newer stable release."
            );
        }
        if status == "installed" && name == "native" {
            println!("Switch PATH to the new version directory to use the installed pair.");
        }
    }
    Ok(0)
}
