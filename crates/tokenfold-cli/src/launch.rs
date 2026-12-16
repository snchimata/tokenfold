mod droid;
mod reuse;
mod runtime;
pub(crate) use runtime::{claude_cloud_backend, upstream};
mod terminal;

use std::io::{self, IsTerminal};
use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    path::{Path, PathBuf},
};

use clap::{Args, ValueEnum};
use serde::Serialize;
use tokenfold_core::TokenFoldError;
use tokenfold_core::transforms::redaction::contains_secret;

pub(super) const CLAUDE_UPSTREAM: &str = "https://api.anthropic.com";
const UNCOMPRESSED_CLIENT_USAGE: &str = "uncompressed";
const CODEX_VERSION: &str = "0.147.0";
const QUIET_ENV: [(&str, &str); 6] = [
    ("NO_COLOR", "1"),
    ("PAGER", "cat"),
    ("GIT_PAGER", "cat"),
    ("CARGO_TERM_PROGRESS_WHEN", "never"),
    ("NPM_CONFIG_PROGRESS", "false"),
    ("PIP_PROGRESS_BAR", "off"),
];

#[derive(Clone, Copy, PartialEq, Eq, Serialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
enum Agent {
    Claude,
    Codex,
    Opencode,
    Gemini,
    Aider,
    Goose,
    Openhands,
    Kimi,
    Vibe,
    Omp,
    Copilot,
    ClaudeFoundry,
    ClaudeVertex,
    Grok,
    Droid,
    Hermes,
}

impl Agent {
    fn cloud(self) -> Option<&'static str> {
        match self {
            Self::ClaudeFoundry => Some("foundry"),
            Self::ClaudeVertex => Some("vertex"),
            _ => None,
        }
    }

    fn claude_base(self) -> (&'static str, &'static str) {
        match self {
            Self::ClaudeFoundry => ("ANTHROPIC_FOUNDRY_BASE_URL", "/anthropic"),
            Self::ClaudeVertex => ("ANTHROPIC_VERTEX_BASE_URL", "/v1"),
            _ => ("ANTHROPIC_BASE_URL", ""),
        }
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
enum Routing {
    Env,
    Argv,
    File,
}

#[derive(Clone, Copy, Serialize)]
struct Target<'a> {
    agent: Agent,
    routing: Routing,
    upstream: &'a str,
    recorded_version: &'static str,
}

const TARGETS: [Target<'static>; 16] = [
    Target {
        agent: Agent::Claude,
        routing: Routing::Env,
        upstream: CLAUDE_UPSTREAM,
        recorded_version: "2.1.178",
    },
    Target {
        agent: Agent::Codex,
        routing: Routing::Argv,
        upstream: "https://api.openai.com",
        recorded_version: CODEX_VERSION,
    },
    Target {
        agent: Agent::Opencode,
        routing: Routing::Env,
        upstream: "https://api.openai.com",
        recorded_version: "1.19.6",
    },
    Target {
        agent: Agent::Gemini,
        routing: Routing::Env,
        upstream: "https://generativelanguage.googleapis.com",
        recorded_version: "0.73.0",
    },
    Target {
        agent: Agent::Aider,
        routing: Routing::Env,
        upstream: "https://api.openai.com",
        recorded_version: "0.86.2",
    },
    Target {
        agent: Agent::Goose,
        routing: Routing::Env,
        upstream: "https://api.openai.com",
        recorded_version: "1.63.0",
    },
    Target {
        agent: Agent::Openhands,
        routing: Routing::Env,
        upstream: "https://api.openai.com",
        recorded_version: "1.16.0",
    },
    Target {
        agent: Agent::Kimi,
        routing: Routing::Env,
        upstream: "https://api.moonshot.ai",
        recorded_version: "1.52.0",
    },
    Target {
        agent: Agent::Vibe,
        routing: Routing::Env,
        upstream: "https://api.mistral.ai",
        recorded_version: "3.2.3",
    },
    Target {
        agent: Agent::Omp,
        routing: Routing::File,
        upstream: "https://api.openai.com",
        recorded_version: "19.6.0",
    },
    Target {
        agent: Agent::Copilot,
        routing: Routing::Env,
        upstream: "https://api.openai.com",
        recorded_version: "1.0.110",
    },
    Target {
        agent: Agent::ClaudeFoundry,
        routing: Routing::Env,
        upstream: "https://<resource>.services.ai.azure.com",
        recorded_version: "2.1.337",
    },
    Target {
        agent: Agent::ClaudeVertex,
        routing: Routing::Env,
        upstream: "https://<region>-aiplatform.googleapis.com",
        recorded_version: "2.1.337",
    },
    Target {
        agent: Agent::Grok,
        routing: Routing::Env,
        upstream: "https://api.x.ai",
        recorded_version: "1.0.112",
    },
    Target {
        agent: Agent::Droid,
        routing: Routing::File,
        upstream: "https://api.openai.com",
        recorded_version: droid::VERSION,
    },
    Target {
        agent: Agent::Hermes,
        routing: Routing::File,
        upstream: "https://api.openai.com",
        recorded_version: "0.19.0",
    },
];

#[derive(Clone, Copy, PartialEq, Eq, Serialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
enum ManualHost {
    Cursor,
    Zcode,
    Cline,
    Continue,
    Antigravity,
}

#[derive(Args)]
pub(crate) struct LaunchArgs {
    #[arg(value_enum, required_unless_present_any = ["list", "print_setup"])]
    agent: Option<Agent>,
    /// List known routing targets without inspecting installed agents or configuration.
    #[arg(long, conflicts_with_all = ["agent", "dry_run", "one_million", "model", "tool_search", "upstream", "stateless", "service_profile", "quiet_env", "forwarded"])]
    list: bool,
    /// Print manual routing instructions as JSON without starting or configuring the host.
    #[arg(long, value_enum, conflicts_with_all = ["list", "agent", "dry_run", "one_million", "model", "tool_search", "upstream", "stateless", "service_profile", "quiet_env", "forwarded"])]
    print_setup: Option<ManualHost>,
    /// Show managed routing without starting a process or changing files.
    #[arg(long)]
    dry_run: bool,
    /// Suppress supported color, paging, and progress output in the agent's environment.
    #[arg(long)]
    quiet_env: bool,
    /// Save bounded redacted wire snapshots to an existing owner-only directory (Claude only).
    #[arg(long, value_name = "DIR", conflicts_with_all = ["list", "print_setup", "stateless", "service_profile"])]
    wire_debug: Option<PathBuf>,
    /// Temporarily route Claude through .claude/settings.local.json instead of the child environment.
    #[arg(long, conflicts_with_all = ["list", "print_setup"])]
    project_settings: bool,
    /// Request Claude Code's 1M context model variant (Sonnet by default).
    #[arg(long = "1m")]
    one_million: bool,
    /// Temporarily supply OpenCode configuration via .opencode/tokenfold.json.
    #[arg(long, conflicts_with_all = ["list", "print_setup"])]
    standalone: bool,
    /// Add a model ID to OpenCode's local provider (repeatable).
    #[arg(long, conflicts_with_all = ["list", "print_setup"])]
    extra_model: Vec<String>,
    /// Model name for Claude Code, OpenCode, Copilot BYOK, Grok, Droid or Hermes.
    #[arg(long)]
    model: Option<String>,
    /// Claude Code tool search: true, auto, auto:N (0–100), or false.
    #[arg(long)]
    tool_search: Option<String>,
    /// Explicit upstream origin. Plain HTTP is allowed only for numeric loopback.
    #[arg(long)]
    upstream: Option<String>,
    /// Register the owned proxy as a temporary, authenticated MCP server for this agent.
    #[arg(long, conflicts_with_all=["list","print_setup","service_profile"])]
    mcp: bool,
    /// Keep the launcher-owned proxy's state in memory instead of writing a run record.
    #[arg(long)]
    stateless: bool,
    /// Require an already running matching Linux service and never start a fallback.
    #[arg(long, value_enum, conflicts_with_all = ["stateless", "upstream"])]
    service_profile: Option<crate::service::Profile>,
    #[arg(last = true, value_name = "ARGS")]
    forwarded: Vec<OsString>,
}

#[derive(Serialize)]
struct Preview<'a> {
    #[serde(flatten)]
    target: Target<'a>,
    env: BTreeMap<&'static str, String>,
    argv: Vec<String>,
    files: &'static [&'static str],
    forwarded_arg_count: usize,
    stateless: bool,
    client_usage: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    wire_debug: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    service_profile: Option<crate::service::Profile>,
}

pub(crate) fn run(mut args: LaunchArgs, config: Option<&Path>) -> Result<i32, TokenFoldError> {
    if let Some(host) = args.print_setup {
        let setup = match host {
            ManualHost::Cursor => {
                "Settings > Models > OpenAI > Base URL override. Use only if the client reaches loopback directly; do not expose the listener for remote requests."
            }
            ManualHost::Zcode => {
                "Model settings > Add provider > Create custom provider. Choose Chat Completions and set Base URL."
            }
            ManualHost::Cline => {
                "Select OpenAI Compatible, set Base URL and enter the upstream model ID."
            }
            ManualHost::Continue => {
                "In the selected model entry set provider: openai and apiBase to the base URL."
            }
            ManualHost::Antigravity => {
                "Antigravity CLI with Gemini API key authentication: set GOOGLE_GEMINI_BASE_URL in the CLI environment, not the Google Account sign-in flow."
            }
        };
        let (upstream, base_url) = if host == ManualHost::Antigravity {
            (
                "https://generativelanguage.googleapis.com",
                "http://127.0.0.1:8787",
            )
        } else {
            ("https://api.openai.com", "http://127.0.0.1:8787/v1")
        };
        println!(
            "{}",
            super::json_pretty(&serde_json::json!({
                "agent": host,
                "routing": "print-only",
                "proxy": ["tokenfold-proxy", "--bind", "127.0.0.1:8787", "--upstream", upstream],
                "base_url": base_url,
                "setup": setup,
                "credentials": "Use the host's own credential settings for this upstream. Never put secrets in the URL.",
            }))?
        );
        return Ok(0);
    }
    let Some(agent) = args.agent else {
        println!("{}", super::json_pretty(&TARGETS)?);
        return Ok(0);
    };
    let mut target = *TARGETS.iter().find(|target| target.agent == agent).unwrap();
    if agent != Agent::Opencode && (args.standalone || !args.extra_model.is_empty()) {
        return Err(invalid(
            "--standalone and --extra-model require launch opencode",
        ));
    }
    if args.project_settings {
        if agent != Agent::Claude {
            return Err(invalid("--project-settings requires launch claude"));
        }
        if env::var_os("CLAUDE_CODE_SIMPLE").is_some_and(|v| v == "1" || v == "true")
            || args
                .forwarded
                .iter()
                .take_while(|arg| *arg != "--")
                .any(|arg| {
                    let arg = arg.to_string_lossy();
                    matches!(
                        arg.split('=').next(),
                        Some(
                            "--settings"
                                | "--setting-sources"
                                | "--bare"
                                | "--worktree"
                                | "-w"
                                | "--remote"
                                | "--cwd"
                        )
                    )
                })
        {
            return Err(invalid(
                "--project-settings requires the current project and local settings source",
            ));
        }
        target.routing = Routing::File;
    }
    let cloud = agent.cloud();
    let origin = if let Some(backend) = cloud {
        Some(tokenfold_core::proxy_registry::claude_cloud_origin(backend)
            .ok_or_else(|| invalid("Claude cloud requires ANTHROPIC_FOUNDRY_RESOURCE or ANTHROPIC_VERTEX_PROJECT_ID and CLOUD_ML_REGION for the selected backend"))?)
    } else if agent == Agent::Gemini {
        gemini_vertex_origin()?
    } else {
        None
    };
    let vertex = agent == Agent::Gemini && origin.is_some();
    if let Some(origin) = origin.as_deref() {
        target.upstream = origin;
    }
    let upstream = runtime::upstream(args.upstream.as_deref().unwrap_or(target.upstream))?;
    let mut env = BTreeMap::new();
    if args.quiet_env {
        env.extend(QUIET_ENV.map(|(name, value)| (name, value.to_owned())));
    }
    let mut argv = Vec::new();
    let mut port = port()?;
    if args.service_profile.is_some() {
        if agent != Agent::Claude
            || config.is_some()
            || (port != 0 && port != crate::service::PROFILE_PORT)
        {
            return Err(invalid(
                "the Claude service profile requires launch claude and its managed config and port",
            ));
        }
        if !args.dry_run && !cfg!(target_os = "linux") {
            return Err(invalid(
                "joining a service profile currently requires Linux",
            ));
        }
        port = crate::service::PROFILE_PORT;
    }
    let stateless = args.stateless
        || cloud.is_some()
        || matches!(
            agent,
            Agent::Codex | Agent::Copilot | Agent::Droid | Agent::Grok
        );
    let wire_debug = args.wire_debug.as_deref();
    if stateless && wire_debug.is_some() {
        return Err(invalid("--wire-debug requires a stateful Claude launch"));
    }
    let mode = match args.service_profile {
        Some(profile) => runtime::ProxyMode::Service(profile),
        None if args.mcp || stateless || wire_debug.is_some() || agent == Agent::Hermes => {
            runtime::ProxyMode::Owned {
                stateless,
                mcp: args.mcp,
                wire_debug,
            }
        }
        None => runtime::ProxyMode::Automatic,
    };
    let local = format!("http://127.0.0.1:{port}");
    match agent {
        Agent::Droid => return droid::run(&args, config, &upstream, port, mode, env),
        Agent::Grok | Agent::Hermes => {
            let hermes = agent == Agent::Hermes;
            if args.one_million
                || args.tool_search.is_some()
                || wire_debug.is_some()
                || (args.mcp && !hermes)
                || (!hermes && upstream != target.upstream && !upstream.starts_with("http://"))
            {
                return Err(invalid(
                    "use the registered agent origin or numeric loopback HTTP, without conflicting launcher options",
                ));
            }
            if hermes
                && ["HERMES_SAFE_MODE", "HERMES_IGNORE_USER_CONFIG"]
                    .iter()
                    .any(|name| env::var_os(name).is_some())
            {
                return Err(invalid(
                    "Hermes requires its isolated configuration; cannot override safe mode",
                ));
            }
            let (name, key, home_var, flag) = if hermes {
                let key = if upstream != target.upstream && !upstream.starts_with("http://") {
                    runtime::validate_https_origin(&upstream)?;
                    "TOKENFOLD_HERMES_API_KEY"
                } else {
                    "OPENAI_API_KEY"
                };
                ("hermes", key, "HERMES_HOME", "-q")
            } else {
                ("grok", "XAI_API_KEY", "GROK_HOME", "-p")
            };
            let prompt = match args.forwarded.as_slice() {
                [] if args.dry_run => None,
                [value] | [_, value]
                    if (args.forwarded.len() == 1 || args.forwarded[0] == flag)
                        && !value.is_empty()
                        && !value.to_string_lossy().starts_with('-') =>
                {
                    Some(value)
                }
                _ => {
                    return Err(invalid(
                        "expected one prompt after -- without native overrides",
                    ));
                }
            };
            let model = args.model.as_deref().unwrap_or("gpt-4o-mini");
            if !plain_model(model) || model.eq_ignore_ascii_case("auto") {
                return Err(invalid("expected a plain provider model identifier"));
            }
            env.insert(home_var, "$TEMP".into());
            if hermes {
                argv.extend(["chat".into(), "--provider".into(), "custom".into()]);
            } else {
                env.insert("GROK_DISABLE_AUTOUPDATER", "1".into());
            }
            // Grok validates an explicit model against discovery even for its native default.
            if hermes || args.model.is_some() {
                argv.extend(["--model".into(), model.to_owned()]);
            }
            argv.push(flag.into());
            let grok_env = |base: &str| {
                [
                    ("GROK_XAI_API_BASE_URL", format!("{base}/v1")),
                    ("GROK_MODELS_BASE_URL", format!("{base}/v1")),
                    ("GROK_MODELS_LIST_URL", format!("{base}/v1/models")),
                ]
            };
            if args.dry_run {
                if !hermes {
                    env.extend(grok_env(&local));
                }
            } else {
                if env::var_os(key).is_none_or(|s| s.is_empty()) {
                    return Err(invalid(&format!("{name} requires {key}")));
                }
                let home = crate::rtk::CaptureDir::private()?;
                let mut child = runtime::local_command(name)?;
                let mut probe = std::process::Command::new(child.get_program());
                for command in [&mut child, &mut probe] {
                    command
                        .envs(&env)
                        .env(home_var, &home.0)
                        .env_remove("CUSTOM_BASE_URL")
                        .env_remove("OPENAI_BASE_URL")
                        .env_remove("OPENAI_API_BASE");
                    for other in [
                        "OPENAI_API_KEY",
                        "TOKENFOLD_HERMES_API_KEY",
                        "XAI_API_KEY",
                        "CUSTOM_API_KEY",
                    ] {
                        if other != key {
                            command.env_remove(other);
                        }
                    }
                }
                probe.env_remove(key).arg("--version");
                let expected = if hermes {
                    format!("Hermes Agent v{} ", target.recorded_version)
                } else {
                    format!("grok {} ", target.recorded_version)
                };
                if !runtime::probe_output(probe, false).is_some_and(|s| s.starts_with(&expected)) {
                    return Err(invalid(&format!(
                        "{name} requires version {}",
                        target.recorded_version
                    )));
                }
                child.args(&argv).arg(prompt.expect("validated prompt"));
                return runtime::run(agent, config, &upstream, port, mode, None, |address| {
                    let base = format!("http://{address}");
                    if hermes {
                        let mut settings = serde_json::json!({
                            "model": {"default": model, "provider": "custom",
                                "base_url": format!("{base}/v1"), "api_key": format!("${{{key}}}")}
                        });
                        if args.mcp {
                            settings["mcp_servers"] = serde_json::json!({"tokenfold": {
                                "url": format!("{base}/mcp"),
                                "headers": {"X-TokenFold-Proxy-Token": format!("${{{MCP_TOKEN_ENV}}}")},
                                "skip_preflight": true,
                                "tools": {"include": ["tokenfold_retrieve"]}
                            }});
                        }
                        let file = std::fs::File::create_new(home.0.join("config.yaml"))?;
                        serde_json::to_writer(file, &settings)
                            .map_err(|_| invalid("cannot write Hermes settings"))?;
                    } else {
                        child.envs(grok_env(&base));
                    }
                    Ok((child, None))
                });
            }
        }
        Agent::Copilot => {
            if args.mcp
                || args.one_million
                || args.tool_search.is_some()
                || (upstream != target.upstream && !upstream.starts_with("http://"))
            {
                return Err(invalid(
                    "Copilot BYOK requires the OpenAI origin or numeric loopback HTTP and does not support MCP or Claude options",
                ));
            }
            if !(args.dry_run && args.forwarded.is_empty()
                || matches!(args.forwarded.as_slice(), [flag, prompt]
                    if (flag == "-p" || flag == "--prompt") && !prompt.is_empty() && !prompt.to_string_lossy().starts_with('-')))
            {
                return Err(invalid(
                    "Copilot BYOK requires -- -p PROMPT without other native options",
                ));
            }
            let model = args.model.as_deref().unwrap_or("gpt-4o-mini");
            if !plain_model(model) || model.eq_ignore_ascii_case("auto") {
                return Err(invalid(
                    "Copilot BYOK requires an explicit plain model identifier",
                ));
            }
            env.extend([
                ("COPILOT_OFFLINE", "true".into()),
                ("COPILOT_AUTO_UPDATE", "false".into()),
                ("COPILOT_PROVIDER_TYPE", "openai".into()),
                ("COPILOT_PROVIDER_BASE_URL", format!("{local}/v1")),
                ("COPILOT_MODEL", model.to_owned()),
            ]);
            if !args.dry_run {
                if env::var_os("COPILOT_PROVIDER_API_KEY").is_none_or(|key| key.is_empty()) {
                    return Err(invalid("Copilot BYOK requires COPILOT_PROVIDER_API_KEY"));
                }
                let home = crate::rtk::CaptureDir::private()?;
                let mut child = runtime::copilot_command(&home.0, target.recorded_version)?;
                child.envs(env).args(args.forwarded);
                return runtime::run(agent, config, &upstream, port, mode, None, |address| {
                    child.env("COPILOT_PROVIDER_BASE_URL", format!("http://{address}/v1"));
                    Ok((child, None))
                });
            }
        }
        Agent::Claude | Agent::ClaudeFoundry | Agent::ClaudeVertex => {
            if cloud.is_some() {
                let backend_flag = if agent == Agent::ClaudeFoundry {
                    "CLAUDE_CODE_USE_FOUNDRY"
                } else {
                    "CLAUDE_CODE_USE_VERTEX"
                };
                if args.mcp
                    || (upstream != target.upstream && !upstream.starts_with("http://"))
                    || runtime::conflicting_backend(Some(backend_flag))
                    || [
                        "ANTHROPIC_BASE_URL",
                        "ANTHROPIC_FOUNDRY_BASE_URL",
                        "ANTHROPIC_VERTEX_BASE_URL",
                    ]
                    .iter()
                    .any(|key| env::var_os(key).is_some())
                {
                    return Err(invalid(
                        "Claude cloud requires its derived origin, no conflicting endpoints or backends, and no launcher MCP",
                    ));
                }
                if args
                    .forwarded
                    .iter()
                    .take_while(|arg| *arg != "--")
                    .any(|arg| {
                        matches!(
                            arg.to_string_lossy().split('=').next(),
                            Some(
                                "--settings"
                                    | "--setting-sources"
                                    | "--remote"
                                    | "--bare"
                                    | "--sdk-url"
                                    | "--chrome"
                            )
                        )
                    })
                {
                    return Err(invalid(
                        "Claude cloud does not accept routing or settings overrides",
                    ));
                }
                env.insert(backend_flag, "1".into());
                // Project and user settings can replace the managed endpoint.
                argv.extend(["--setting-sources".into(), String::new()]);
            }
            if !args.project_settings {
                let (key, suffix) = agent.claude_base();
                env.insert(key, format!("{local}{suffix}"));
            }
            if let Some(search) = args.tool_search.as_deref() {
                if !valid_tool_search(search) {
                    return Err(invalid(
                        "--tool-search expects true, auto, auto:N (0–100), or false",
                    ));
                }
                if env::var_os("ENABLE_TOOL_SEARCH").is_none() {
                    env.insert("ENABLE_TOOL_SEARCH", search.to_owned());
                }
            }
            if args.one_million || args.model.is_some() {
                let forwarded_model = take_claude_model(&mut args.forwarded)?;
                if args.model.is_some() && forwarded_model.is_some() {
                    return Err(invalid("specify Claude's --model only once"));
                }
                let model = args
                    .model
                    .or(forwarded_model)
                    .unwrap_or_else(|| "sonnet".into());
                argv.extend(["--model".into(), claude_model(&model, args.one_million)?]);
            }
        }
        Agent::Aider | Agent::Goose | Agent::Openhands | Agent::Kimi | Agent::Vibe | Agent::Omp => {
            if args.mcp
                || args.one_million
                || args.tool_search.is_some()
                || args.model.is_some()
                || wire_debug.is_some()
            {
                return Err(invalid(
                    "put native agent options after --; launcher MCP and wire debug are unsupported",
                ));
            }
            if upstream != target.upstream && !upstream.starts_with("http://") {
                return Err(invalid(
                    "this target requires its registered API origin or numeric loopback HTTP",
                ));
            }
            let (name, key) = match agent {
                Agent::Kimi => ("kimi", "KIMI_API_KEY"),
                Agent::Vibe => ("vibe", "MISTRAL_API_KEY"),
                Agent::Omp => ("omp", "OPENAI_API_KEY"),
                Agent::Aider => ("aider", "OPENAI_API_KEY"),
                Agent::Goose => ("goose", "OPENAI_API_KEY"),
                Agent::Openhands => ("openhands", "LLM_API_KEY"),
                _ => unreachable!(),
            };
            let conflicts = args.forwarded.iter().any(|arg| {
                let Some(arg) = arg.to_str() else { return true };
                let flag = arg.split('=').next().unwrap_or_default();
                match agent {
                    Agent::Kimi | Agent::Vibe | Agent::Omp => {
                        flag.starts_with("-m")
                            || matches!(
                                flag,
                                "--model"
                                    | "--provider"
                                    | "--config"
                                    | "--config-file"
                                    | "--profile"
                                    | "--agent-dir"
                                    | "--api-key"
                                    | "--base-url"
                                    | "--agent"
                                    | "--models"
                                    | "--settings"
                            )
                    }
                    Agent::Aider => {
                        flag.starts_with("-c")
                            || (flag.len() > 2
                                && ["--openai-api-base", "--set-env", "--env-file", "--config"]
                                    .iter()
                                    .any(|option| option.starts_with(flag)))
                            || flag == "--api-base"
                    }
                    Agent::Goose => {
                        matches!(flag, "--provider" | "--recipe" | "--profile" | "--resume")
                    }
                    Agent::Openhands => matches!(
                        flag,
                        "--override-with-envs" | "--llm-config" | "--settings-file"
                    ),
                    _ => false,
                }
            });
            if conflicts {
                return Err(invalid(
                    "conflicting native routing or configuration option",
                ));
            }
            if agent == Agent::Kimi {
                argv.extend(["--config".into(), r#"{"telemetry":false}"#.into()]);
            } else if agent == Agent::Omp {
                argv.extend(["--model".into(), "tokenfold/gpt-4o-mini".into()]);
            } else if agent == Agent::Goose {
                if args.forwarded.first().is_some_and(|a| a != "run")
                    || (!args.dry_run && args.forwarded.is_empty())
                {
                    return Err(invalid(
                        "Goose routing requires -- run followed by native options",
                    ));
                }
                if !args.dry_run {
                    args.forwarded.remove(0);
                }
                argv.extend(["run".into(), "--provider".into(), "openai".into()]);
            } else if agent == Agent::Openhands {
                if args
                    .forwarded
                    .first()
                    .is_some_and(|a| !a.to_string_lossy().starts_with('-'))
                {
                    return Err(invalid(
                        "OpenHands routing supports only local TUI or headless options",
                    ));
                }
                argv.push("--override-with-envs".into());
            }
            let route_env = |origin: &str| {
                let base = format!("{origin}/v1");
                match agent {
                    Agent::Kimi => vec![
                        ("KIMI_BASE_URL", base),
                        ("KIMI_MODEL_NAME", "kimi-k2.5".into()),
                        ("KIMI_CLI_NO_AUTO_UPDATE", "1".into()),
                        ("KIMI_DISABLE_TELEMETRY", "1".into()),
                    ],
                    Agent::Vibe => {
                        let providers = serde_json::json!([{
                            "name":"tokenfold", "api_base":base,
                            "api_key_env_var":"MISTRAL_API_KEY", "api_style":"openai",
                            "backend":"mistral", "preserve_api_base":true
                        }]);
                        let models = serde_json::json!({"tokenfold":{
                            "name":"mistral-large-4-0", "provider":"tokenfold",
                            "alias":"tokenfold", "max_context_length":32768
                        }});
                        vec![
                            ("VIBE_PROVIDERS", providers.to_string()),
                            ("VIBE_MODELS", models.to_string()),
                            ("VIBE_ACTIVE_MODEL", "tokenfold".into()),
                            ("VIBE_ENABLE_TELEMETRY", "false".into()),
                            ("VIBE_EXPERIMENTAL_SHARED_APP_SERVER", "0".into()),
                        ]
                    }
                    Agent::Omp => vec![],
                    Agent::Aider => vec![
                        ("OPENAI_API_BASE", base.clone()),
                        ("OPENAI_BASE_URL", base.clone()),
                        ("AIDER_OPENAI_API_BASE", base),
                    ],
                    Agent::Goose => vec![
                        ("GOOSE_PROVIDER", "openai".into()),
                        ("OPENAI_HOST", origin.into()),
                        ("OPENAI_BASE_URL", base),
                        ("OPENAI_BASE_PATH", "v1/chat/completions".into()),
                    ],
                    Agent::Openhands => vec![("LLM_BASE_URL", base)],
                    _ => unreachable!(),
                }
            };
            if !args.dry_run {
                if !env::var(key).is_ok_and(|v| !v.trim().is_empty()) {
                    return Err(invalid(&format!("{name} launch requires {key}")));
                }
                if agent == Agent::Openhands
                    && !env::var("LLM_MODEL").is_ok_and(|m| {
                        m.strip_prefix("openai/")
                            .is_some_and(|id| !id.trim().is_empty())
                    })
                {
                    return Err(invalid("OpenHands requires LLM_MODEL=openai/<model>"));
                }
                let mut child = runtime::local_command(name)?;
                child.envs(env).args(&argv).args(&args.forwarded);
                return runtime::run(agent, config, &upstream, port, mode, None, |address| {
                    let origin = format!("http://{address}");
                    child.envs(route_env(&origin));
                    let route = if agent == Agent::Omp {
                        let root = tokenfold_core::paths::data_dir();
                        let config=serde_json::json!({"providers":{"tokenfold":{
                            "baseUrl":format!("{origin}/v1"),"api":"openai-completions",
                            "apiKey":"OPENAI_API_KEY","models":[{"id":"gpt-4o-mini","name":"gpt-4o-mini"}]
                        }}}).to_string();
                        child
                            .env("PI_CODING_AGENT_DIR", root.join("omp"))
                            .env_remove("PI_PROFILE");
                        Some(crate::agent_config::ProjectRoute::omp(&root, &config)?)
                    } else {
                        None
                    };
                    Ok((child, route))
                });
            }
            env.extend(route_env(&local));
            if agent == Agent::Omp {
                env.insert("PI_CODING_AGENT_DIR", "$TOKENFOLD_DATA_DIR/omp".into());
            }
        }
        Agent::Gemini => {
            if args.mcp
                || args.one_million
                || args.tool_search.is_some()
                || args.model.is_some()
                || wire_debug.is_some()
            {
                return Err(invalid(
                    "Gemini does not support launcher --mcp, --1m, --tool-search, --model or --wire-debug; put native flags after --",
                ));
            }
            if upstream != target.upstream && !upstream.starts_with("http://") {
                return Err(invalid(
                    "Gemini requires the selected Google API origin or numeric loopback HTTP",
                ));
            }
            let (key, other) = if vertex {
                ("GOOGLE_VERTEX_BASE_URL", "GOOGLE_GEMINI_BASE_URL")
            } else {
                ("GOOGLE_GEMINI_BASE_URL", "GOOGLE_VERTEX_BASE_URL")
            };
            if !args.dry_run {
                let set = |name| env::var(name).is_ok_and(|value| !value.trim().is_empty());
                if vertex {
                    if !(set("GOOGLE_API_KEY")
                        || set("GOOGLE_CLOUD_PROJECT")
                        || set("GOOGLE_CLOUD_PROJECT_ID"))
                    {
                        return Err(invalid(
                            "Vertex requires GOOGLE_API_KEY or a Google Cloud project",
                        ));
                    }
                } else if !set("GEMINI_API_KEY") {
                    return Err(invalid("Gemini launch requires GEMINI_API_KEY"));
                }
                let mut child = runtime::local_command("gemini")?;
                child.envs(env).env_remove(other).args(&args.forwarded);
                return runtime::run(agent, config, &upstream, port, mode, None, |address| {
                    child.env(key, format!("http://{address}"));
                    Ok((child, None))
                });
            }
            env.insert(key, local);
        }
        Agent::Opencode => {
            if args.mcp || args.one_million || args.tool_search.is_some() || wire_debug.is_some() {
                return Err(invalid(
                    "OpenCode does not support --mcp, --1m, --tool-search or --wire-debug",
                ));
            }
            if upstream != target.upstream && !upstream.starts_with("http://") {
                return Err(invalid(
                    "OpenCode requires the OpenAI API or a numeric loopback HTTP upstream",
                ));
            }
            let model = args.model.as_deref().unwrap_or("gpt-4o-mini");
            let models = opencode_models(model, &args.extra_model)?;
            let document = |local: &str| {
                serde_json::json!({
                    // OpenCode otherwise edits the file on startup, breaking exact ownership.
                    "$schema": "https://opencode.ai/config.json",
                    "enabled_providers": ["tokenfold"],
                    "model": format!("tokenfold/{model}"),
                    "provider": {"tokenfold": {
                        "npm": "@ai-sdk/openai-compatible", "name": "Tokenfold",
                        "options": {"baseURL": format!("{local}/v1"), "apiKey": "{env:OPENAI_API_KEY}"},
                        "models": models
                    }}
                }).to_string()
            };
            if args.standalone {
                target.routing = Routing::File;
            }
            if !args.dry_run {
                if ["OPENCODE_CONFIG", "OPENCODE_CONFIG_CONTENT"]
                    .iter()
                    .any(|key| env::var_os(key).is_some())
                {
                    return Err(invalid(
                        "unset OPENCODE_CONFIG and OPENCODE_CONFIG_CONTENT before launching OpenCode",
                    ));
                }
                let mut child = runtime::local_command("opencode")?;
                child.envs(env).args(&args.forwarded);
                return runtime::run(agent, config, &upstream, port, mode, None, |address| {
                    let content = document(&format!("http://{address}"));
                    let route = if args.standalone {
                        let project = env::current_dir()?;
                        child.env(
                            "OPENCODE_CONFIG",
                            crate::agent_config::Integration::OpenCodeRoute.path(&project),
                        );
                        Some(crate::agent_config::ProjectRoute::opencode(
                            &project, &content,
                        )?)
                    } else {
                        child.env("OPENCODE_CONFIG_CONTENT", content);
                        None
                    };
                    Ok((child, route))
                });
            }
            if args.standalone {
                env.insert("OPENCODE_CONFIG", ".opencode/tokenfold.json".into());
            } else {
                env.insert("OPENCODE_CONFIG_CONTENT", document(&local));
            }
        }
        Agent::Codex => {
            if args.one_million || args.model.is_some() || args.tool_search.is_some() {
                return Err(invalid(
                    "launcher --1m, --model and --tool-search are Claude-only; put native Codex flags after --",
                ));
            }
            check_codex_args(&args.forwarded)?;
            if args.dry_run {
                argv = codex_route(codex_exec_prefix(&args.forwarded), &local, args.mcp);
                env.extend(
                    runtime::codex_http_proxy(&local, "127.0.0.1").map(|(k, v)| (k, v.to_owned())),
                );
            }
        }
    }
    if args.mcp
        && agent == Agent::Claude
        && args.forwarded.iter().any(|a| {
            a == "--mcp-config" || a.to_str().is_some_and(|s| s.starts_with("--mcp-config="))
        })
    {
        return Err(invalid("use either launch --mcp or Claude --mcp-config"));
    }
    if !args.dry_run {
        if agent == Agent::Codex {
            let exec = codex_exec_prefix(&args.forwarded);
            let forwarded = &args.forwarded[usize::from(exec.is_some())..];
            check_live_codex_args(forwarded, exec.is_some())?;
            if exec.is_none() && !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
                return Err(invalid(
                    "interactive Codex launch requires a terminal; use exec for non-interactive runs or --dry-run to preview",
                ));
            }
            // runtime::upstream only admits plaintext HTTP on numeric loopback.
            if upstream != target.upstream && !upstream.starts_with("http://") {
                return Err(invalid(
                    "Codex launch requires the OpenAI API or a numeric loopback HTTP upstream",
                ));
            }
            let mut child = runtime::codex_command(exec.is_none())?;
            child.envs(env);
            let terminal = exec
                .is_none()
                .then(terminal::TerminalState::capture)
                .transpose()?;
            return runtime::run(agent, config, &upstream, port, mode, terminal, |address| {
                let local = format!("http://{address}");
                child
                    .args(codex_route(exec, &local, args.mcp))
                    .args(forwarded);
                child.envs(runtime::codex_http_proxy(&local, "127.0.0.1"));
                Ok((child, None))
            });
        }
        let mut child = if cloud.is_some() {
            runtime::cloud_command(
                agent,
                target.recorded_version,
                upstream.starts_with("http://"),
            )?
        } else {
            runtime::claude_command()?
        };
        child.envs(env);
        return runtime::run(agent, config, &upstream, port, mode, None, |address| {
            let local = format!("http://{address}");
            if args.mcp {
                child.args(mcp_args(agent, &local));
            }
            child.args(&argv).args(&args.forwarded);
            let route = if args.project_settings {
                child.env_remove("ANTHROPIC_BASE_URL");
                Some(crate::agent_config::ProjectRoute::install(
                    &env::current_dir()?,
                    &local,
                )?)
            } else {
                let (key, suffix) = agent.claude_base();
                child.env(key, format!("{local}{suffix}"));
                None
            };
            Ok((child, route))
        });
    }
    if args.mcp && !matches!(agent, Agent::Hermes | Agent::Codex) {
        let registration = mcp_args(agent, &format!("http://127.0.0.1:{port}"));
        if matches!(agent, Agent::Claude) {
            argv.splice(..0, registration);
        } else {
            argv.extend(registration);
        }
    }
    println!(
        "{}",
        super::json_pretty(&Preview {
            target: Target {
                upstream: &upstream,
                ..target
            },
            env,
            argv,
            files: if agent == Agent::Hermes {
                &["$TEMP/config.yaml"]
            } else if agent == Agent::Omp {
                &["$TOKENFOLD_DATA_DIR/omp/models.yml"]
            } else if args.standalone {
                &[".opencode/tokenfold.json"]
            } else if args.project_settings {
                &[".claude/settings.local.json"]
            } else {
                &[]
            },
            forwarded_arg_count: args.forwarded.len(),
            service_profile: args.service_profile,
            wire_debug: wire_debug.map(|_| true),
            stateless,
            client_usage: if !matches!(agent, Agent::Codex | Agent::Copilot) {
                UNCOMPRESSED_CLIENT_USAGE
            } else {
                "provider"
            },
        })?
    );
    Ok(0)
}

const MCP_TOKEN_ENV: &str = "TOKENFOLD_LAUNCH_MCP_TOKEN";

fn mcp_args(agent: Agent, local: &str) -> [String; 2] {
    let url = format!("{local}/mcp");
    match agent {
        Agent::Claude => {
            let config = serde_json::json!({"mcpServers": {"tokenfold": {
                "type": "http",
                "url": url,
                "headers": {"X-TokenFold-Proxy-Token": format!("${{{MCP_TOKEN_ENV}}}")}
            }}});
            ["--mcp-config".into(), config.to_string()]
        }
        Agent::ClaudeFoundry
        | Agent::ClaudeVertex
        | Agent::Opencode
        | Agent::Gemini
        | Agent::Aider
        | Agent::Goose
        | Agent::Openhands
        | Agent::Kimi
        | Agent::Vibe
        | Agent::Omp
        | Agent::Grok
        | Agent::Hermes
        | Agent::Droid
        | Agent::Copilot => {
            unreachable!("target rejects --mcp")
        }
        Agent::Codex => [
            "-c".into(),
            format!(
                r#"mcp_servers.tokenfold={{url="{url}",env_http_headers={{X-TokenFold-Proxy-Token="{MCP_TOKEN_ENV}"}}}}"#
            ),
        ],
    }
}

fn gemini_vertex_origin() -> Result<Option<String>, TokenFoldError> {
    if [
        "GOOGLE_GENAI_USE_GCA",
        "GEMINI_CLI_USE_COMPUTE_ADC",
        "CLOUD_SHELL",
    ]
    .iter()
    .any(|name| env::var_os(name).is_some_and(|v| v == "true"))
    {
        return Err(invalid(
            "Gemini launch supports Gemini API key or Vertex AI authentication only",
        ));
    }
    match env::var("GOOGLE_GENAI_USE_VERTEXAI").as_deref() {
        Ok("true") => {
            let location = env::var("GOOGLE_CLOUD_LOCATION").unwrap_or_default();
            tokenfold_core::models::vertex_origin_for_location(&location)
                .map(Some)
                .ok_or_else(|| {
                    invalid("Vertex requires a standard regional or global GOOGLE_CLOUD_LOCATION")
                })
        }
        Ok("false" | "") | Err(env::VarError::NotPresent) => Ok(None),
        _ => Err(invalid("GOOGLE_GENAI_USE_VERTEXAI must be true or false")),
    }
}

fn plain_model(id: &str) -> bool {
    id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
        && !contains_secret(id.as_bytes())
}

fn opencode_models(
    model: &str,
    extra: &[String],
) -> Result<serde_json::Map<String, serde_json::Value>, TokenFoldError> {
    use serde_json::json;
    let mut models = serde_json::Map::new();
    for id in std::iter::once(model).chain(extra.iter().map(String::as_str)) {
        if !plain_model(id) {
            return Err(invalid("OpenCode expects a plain model identifier"));
        }
        models.insert(id.to_owned(), json!({"name": id}));
    }
    Ok(models)
}

fn invalid(message: &str) -> TokenFoldError {
    TokenFoldError::InvalidInput(message.into())
}

fn port() -> Result<u16, TokenFoldError> {
    match env::var("TOKENFOLD_PORT") {
        Ok(value) if value.bytes().all(|b| b.is_ascii_digit()) => value.parse().ok(),
        Err(env::VarError::NotPresent) => Some(0),
        _ => None,
    }
    .ok_or_else(|| invalid("TOKENFOLD_PORT must be a decimal port (0–65535)"))
}

pub(crate) fn valid_tool_search(value: &str) -> bool {
    matches!(value, "true" | "auto" | "false")
        || value.strip_prefix("auto:").is_some_and(|percent| {
            percent.bytes().all(|b| b.is_ascii_digit())
                && percent.parse::<u8>().is_ok_and(|n| n <= 100)
        })
}

fn take_claude_model(forwarded: &mut Vec<OsString>) -> Result<Option<String>, TokenFoldError> {
    let mut model = None;
    let mut index = 0;
    while let Some(arg) = forwarded.get(index) {
        if arg == "--" {
            break;
        }
        let (value, end) = if arg == "--model" {
            (
                forwarded.get(index + 1).and_then(|arg| arg.to_str()),
                index + 2,
            )
        } else if let Some(value) = arg.to_str().and_then(|arg| arg.strip_prefix("--model=")) {
            (Some(value), index + 1)
        } else {
            index += 1;
            continue;
        };
        let value = value.ok_or_else(|| invalid("Claude's --model expects a model name"))?;
        if model.replace(value.to_owned()).is_some() {
            return Err(invalid("specify Claude's --model only once"));
        }
        forwarded.drain(index..end);
    }
    Ok(model)
}

fn claude_model(model: &str, one_million: bool) -> Result<String, TokenFoldError> {
    let mut base = model;
    while let Some(unsuffixed) = base
        .strip_suffix("[1m]")
        .or_else(|| base.strip_suffix("[1M]"))
    {
        base = unsuffixed;
    }
    if base.is_empty()
        || base.starts_with('-')
        || !base
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'@'))
        || contains_secret(base.as_bytes())
    {
        return Err(invalid("Claude's --model expects a model identifier"));
    }
    Ok(if one_million {
        format!("{base}[1m]")
    } else {
        model.into()
    })
}

fn codex_exec_prefix(args: &[OsString]) -> Option<&str> {
    args.first()?
        .to_str()
        .filter(|arg| matches!(*arg, "exec" | "e"))
}

fn codex_route(command: Option<&str>, local: &str, mcp: bool) -> Vec<String> {
    // `exec` resolves its own overrides; this prefix is also used in the non-executing preview.
    let mut argv: Vec<_> = command
        .into_iter()
        .map(str::to_owned)
        .chain([
            "-c".into(),
            "model_provider=\"openai\"".into(),
            "-c".into(),
            format!("openai_base_url=\"{local}/v1\""),
        ])
        .collect();
    if mcp {
        argv.extend(mcp_args(Agent::Codex, local));
    }
    if command.is_some() {
        argv.extend([
            "-c".into(),
            "cli_auth_credentials_store=\"ephemeral\"".into(),
        ]);
    }
    argv
}

fn check_live_codex_args(forwarded: &[OsString], exec: bool) -> Result<(), TokenFoldError> {
    let invalid_args = || {
        invalid(if exec {
            "unsupported Codex exec arguments; launch accepts --json, --ephemeral, --skip-git-repo-check, --model, --sandbox, resume --last and one prompt"
        } else {
            "unsupported interactive Codex arguments; launch accepts --no-alt-screen, --model, --sandbox, resume --last and one prompt (put a root prompt after Codex's --)"
        })
    };
    let mut args = forwarded.iter();
    let mut resumed = false;
    while let Some(arg) = args.next() {
        match arg.to_str().ok_or_else(invalid_args)? {
            "--json" | "--ephemeral" | "--skip-git-repo-check" if exec => {}
            "--no-alt-screen" if !exec => {}
            "--model" | "-m" => {
                if !args
                    .next()
                    .and_then(|value| value.to_str())
                    .is_some_and(|value| !value.is_empty() && !value.starts_with('-'))
                {
                    return Err(invalid_args());
                }
            }
            "--sandbox" | "-s" if !resumed || !exec => {
                if !args
                    .next()
                    .and_then(|value| value.to_str())
                    .is_some_and(|value| matches!(value, "read-only" | "workspace-write"))
                {
                    return Err(invalid_args());
                }
            }
            "resume" if !resumed => {
                if args.next().is_none_or(|value| value != "--last") {
                    return Err(invalid_args());
                }
                resumed = true;
            }
            "--" if args.len() <= 1 => return Ok(()),
            // Native exec treats these as subcommands unless disambiguated by "--".
            "review" | "help" if !resumed => return Err(invalid_args()),
            prompt
                if (exec || resumed)
                    && (!prompt.starts_with('-') || prompt == "-")
                    && args.len() == 0 =>
            {
                return Ok(());
            }
            _ => return Err(invalid_args()),
        }
    }
    Ok(())
}

fn check_codex_args(forwarded: &[OsString]) -> Result<(), TokenFoldError> {
    const WEBSOCKET: &str =
        "this Codex setup requires the WebSocket relay, which is not available yet";
    const OVERRIDE: &str = "Codex routing overrides cannot be combined with launch; the built-in OpenAI route is managed by Tokenfold";
    let exec = codex_exec_prefix(forwarded).is_some();
    let mut args = forwarded.iter().peekable();
    while let Some(arg) = args.next() {
        let Some(arg) = arg.to_str() else { continue };
        if arg == "--" {
            break;
        }
        if matches!(
            arg,
            "-C" | "--cd" | "-m" | "--model" | "-s" | "--sandbox" | "--add-dir"
        ) && args
            .peek()
            .and_then(|value| value.to_str())
            .is_some_and(|value| !value.starts_with('-'))
        {
            args.next();
            continue;
        }
        if !exec && matches!(arg, "exec" | "e") {
            return Err(invalid("put Codex exec or e first after Tokenfold's --"));
        }
        if (!exec
            && matches!(
                arg,
                "remote-control"
                    | "app-server"
                    | "exec-server"
                    | "mcp-server"
                    | "cloud"
                    | "cloud-tasks"
                    | "app"
            ))
            || ["--remote", "--remote-auth-token-env", "--psp"]
                .iter()
                .any(|flag| {
                    arg == *flag
                        || arg
                            .strip_prefix(flag)
                            .is_some_and(|tail| tail.starts_with('='))
                })
        {
            return Err(invalid(
                "Codex remote and server modes are not supported by Tokenfold launch",
            ));
        }
        if arg == "--oss"
            || ["--profile", "--local-provider"].iter().any(|flag| {
                arg == *flag
                    || arg
                        .strip_prefix(flag)
                        .is_some_and(|tail| tail.starts_with('='))
            })
            || arg.starts_with("-p") && !arg.starts_with("--")
        {
            return Err(invalid(OVERRIDE));
        }
        if arg == "--enable" || arg.starts_with("--enable=") {
            let feature = arg
                .strip_prefix("--enable=")
                .or_else(|| args.next().and_then(|a| a.to_str()));
            if feature.is_some_and(ws_feature) {
                return Err(invalid(WEBSOCKET));
            }
            continue;
        }
        let config = if matches!(arg, "-c" | "--config") {
            args.next().and_then(|a| a.to_str())
        } else if let Some(config) = arg
            .strip_prefix("--config=")
            .or_else(|| arg.strip_prefix("-c"))
        {
            Some(config.trim_start_matches('='))
        } else {
            continue;
        };
        let (key, value) = config
            .and_then(|setting| setting.split_once('='))
            .ok_or_else(|| invalid("Codex --config expects KEY=VALUE"))?;
        // Parse the dotted key rather than guessing where a TOML quoted component begins.
        let path = format!("{key} = false")
            .parse::<toml::Table>()
            .map_err(|_| invalid("Codex --config has an invalid key"))?;
        if path.contains_key("experimental_realtime_ws_base_url")
            || path.contains_key("experimental_realtime_webrtc_call_base_url")
            || path
                .get("features")
                .and_then(toml::Value::as_table)
                .is_some_and(|features| {
                    features.keys().any(|name| ws_feature(name)) && value.trim() != "false"
                })
        {
            return Err(invalid(WEBSOCKET));
        }
        if [
            "openai_base_url",
            "model_provider",
            "model_providers",
            "chatgpt_base_url",
            "forced_login_method",
            "gateway",
            "profile",
            "profiles",
            "features",
        ]
        .iter()
        .any(|key| path.contains_key(*key))
        {
            return Err(invalid(OVERRIDE));
        }
    }
    Ok(())
}

fn ws_feature(feature: &str) -> bool {
    matches!(
        feature,
        "realtime_conversation" | "responses_websockets" | "responses_websockets_v2"
    )
}
