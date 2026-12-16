use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
use std::{env, thread};

use tokenfold_core::TokenFoldError;
use tokenfold_core::proxy_registry::{
    LAUNCH_CLAUDE_CLOUD_ENV, LAUNCH_CODEX_API_ENV, LAUNCH_COPILOT_ENV, MAX_RECORD_BYTES, ProxyRun,
};
use tokenfold_core::retrieval_store::hex_sha256;
use tokenfold_core::transforms::redaction::contains_secret;

const POLL: Duration = Duration::from_millis(50);
const SHUTDOWN_SECS: u64 = 3;

pub(crate) fn upstream(raw: &str) -> Result<String, TokenFoldError> {
    let invalid = || {
        super::invalid(
            "--upstream needs a credential-free HTTPS origin or numeric loopback HTTP origin",
        )
    };
    if raw.contains(['?', '#', '\\']) || contains_secret(raw.as_bytes()) {
        return Err(invalid());
    }
    let uri: http::Uri = raw.parse().map_err(|_| invalid())?;
    let scheme = uri.scheme_str().ok_or_else(invalid)?;
    let authority = uri.authority().ok_or_else(invalid)?;
    let host = authority.host();
    let port = authority.as_str().strip_prefix(host).ok_or_else(invalid)?;
    if host.is_empty()
        || authority.as_str().contains('@')
        || uri.path() != "/"
        || (!port.is_empty()
            && (!port.starts_with(':') || authority.port_u16().is_none_or(|port| port == 0)))
        || !(scheme == "https"
            || scheme == "http"
                && host
                    .trim_matches(['[', ']'])
                    .parse::<IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback()))
    {
        return Err(invalid());
    }
    Ok(format!("{scheme}://{authority}"))
}

pub(super) fn validate_https_origin(origin: &str) -> Result<(), TokenFoldError> {
    // runtime::upstream already rejects paths, userinfo, queries, fragments and bad ports.
    let uri: http::Uri = upstream(origin)?
        .parse()
        .map_err(|_| super::invalid("invalid provider origin"))?;
    let host = uri.host().unwrap_or_default();
    if uri.scheme_str() != Some("https")
        || host.len() > 253
        || !host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return Err(super::invalid(
            "expected an HTTPS origin with a valid DNS hostname",
        ));
    }
    Ok(())
}

pub(crate) fn claude_cloud_backend() -> bool {
    conflicting_backend(None)
}

pub(super) fn conflicting_backend(selected: Option<&str>) -> bool {
    [
        "CLAUDE_CODE_USE_ANTHROPIC_AWS",
        "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
        "CLAUDE_CODE_USE_MANTLE",
    ]
    .into_iter()
    .any(|backend| {
        Some(backend) != selected
            && env::var_os(backend)
                .is_some_and(|value| !value.is_empty() && value != "0" && value != "false")
    })
}

pub(super) fn cloud_command(
    agent: super::Agent,
    version: &str,
    loopback: bool,
) -> Result<Command, TokenFoldError> {
    // Never ask a cloud credential chain for tokens destined for a local test server.
    if loopback {
        let explicit = if agent == super::Agent::ClaudeFoundry {
            env::var_os("ANTHROPIC_FOUNDRY_API_KEY").is_some_and(|s| !s.is_empty())
                && env::var_os("ANTHROPIC_FOUNDRY_AUTH_TOKEN").is_none()
        } else {
            env::var("CLAUDE_CODE_SKIP_VERTEX_AUTH").as_deref() == Ok("1")
                && env::var_os("ANTHROPIC_AUTH_TOKEN").is_some_and(|s| !s.is_empty())
        };
        if !explicit {
            return Err(super::invalid(
                "Claude cloud loopback testing requires explicit test credentials, not automatic cloud authentication",
            ));
        }
    }
    let mut command = local_command("claude")?;
    let mut probe = Command::new(command.get_program());
    probe
        .arg("--version")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
    let expected = format!("{version} (Claude Code)");
    if !probe_output(probe, false).is_some_and(|out| out.trim() == expected) {
        return Err(super::invalid(&format!(
            "Claude cloud launch requires Claude Code {version}"
        )));
    }
    command.env_remove("ANTHROPIC_FOUNDRY_RESOURCE");
    Ok(command)
}

pub(super) fn claude_command() -> Result<Command, TokenFoldError> {
    if claude_cloud_backend() {
        return Err(super::invalid(
            "this Claude cloud backend does not use ANTHROPIC_BASE_URL; direct Claude API mode is required",
        ));
    }
    local_command("claude")
}

pub(super) fn local_command(name: &str) -> Result<Command, TokenFoldError> {
    let exe = format!("{name}{}", env::consts::EXE_SUFFIX);
    let path = crate::find_on_path(&exe);
    // Do not pass untrusted prompt arguments through an npm batch wrapper.
    #[cfg(windows)]
    if name == "claude"
        && path.is_none()
        && let Some(shim) = crate::find_on_path("claude.cmd")
    {
        let native = shim
            .with_file_name("node_modules")
            .join("@anthropic-ai/claude-code/bin/claude.exe");
        if native.is_file() {
            return Ok(local_hop(Command::new(native)));
        }
    }
    #[cfg(windows)]
    if name == "gemini"
        && path.is_none()
        && let Some(shim) = crate::find_on_path("gemini.cmd")
        && let Some(node) = crate::find_on_path("node.exe")
    {
        let script = shim
            .with_file_name("node_modules")
            .join("@google/gemini-cli/bundle/gemini.js");
        if script.is_file() {
            let mut command = Command::new(node);
            command.arg(script);
            return Ok(local_hop(command));
        }
    }
    let path = path.ok_or_else(|| {
        let display = match name {
            "claude" => "Claude Code",
            "opencode" => "OpenCode",
            "gemini" => "Gemini CLI",
            _ => name,
        };
        TokenFoldError::ConfigError(format!("native {display} executable not found on PATH"))
    })?;
    Ok(local_hop(Command::new(path)))
}

fn local_hop(mut command: Command) -> Command {
    // Do not send agent authentication or request bytes to an inherited HTTP proxy for the local hop.
    for (key, fallback) in [("NO_PROXY", "no_proxy"), ("no_proxy", "NO_PROXY")] {
        let mut exclusions = env::var_os(key)
            .or_else(|| env::var_os(fallback))
            .unwrap_or_default();
        if !exclusions.is_empty() {
            exclusions.push(",");
        }
        exclusions.push("127.0.0.1");
        command.env(key, exclusions);
    }
    command
}

pub(super) fn codex_command(interactive: bool) -> Result<Command, TokenFoldError> {
    if !env::var("CODEX_API_KEY").is_ok_and(|key| !key.trim().is_empty())
        || env::var_os("CODEX_ACCESS_TOKEN").is_some_and(|token| !token.is_empty())
    {
        return Err(super::invalid(
            "Codex launch requires CODEX_API_KEY and no CODEX_ACCESS_TOKEN",
        ));
    }
    let exe = format!("codex{}", env::consts::EXE_SUFFIX);
    let path = crate::find_on_path(&exe).ok_or_else(|| {
        TokenFoldError::ConfigError("native Codex executable not found on PATH".into())
    })?;
    let version = format!("codex-cli {}", super::CODEX_VERSION);
    if !codex_probe(&path, &["--version"], false).is_some_and(|output| output.trim() == version) {
        return Err(super::invalid(&format!(
            "Codex launch requires the verified Codex CLI version {}",
            super::CODEX_VERSION
        )));
    }
    // The stock TUI only uses a native saved login. The proxy checks the actual key.
    if interactive
        && !codex_probe(&path, &["login", "status"], true).is_some_and(|output| {
            output
                .lines()
                .any(|line| line.starts_with("Logged in using an API key - "))
        })
    {
        return Err(super::invalid(
            "interactive Codex launch requires a native saved API-key login matching CODEX_API_KEY",
        ));
    }
    Ok(Command::new(path))
}

fn clear_copilot_env(command: &mut Command) {
    for (key, _) in env::vars_os() {
        let name = key.to_string_lossy().to_ascii_uppercase();
        if (name.starts_with("COPILOT_") && name != "COPILOT_PROVIDER_API_KEY")
            || name.starts_with("GITHUB_COPILOT_")
            || matches!(
                name.as_str(),
                "GITHUB_TOKEN" | "GH_TOKEN" | "GH_ENTERPRISE_TOKEN" | "GITHUB_ENTERPRISE_TOKEN"
            )
        {
            command.env_remove(key);
        }
    }
}

pub(super) fn copilot_command(home: &Path, version: &str) -> Result<Command, TokenFoldError> {
    let mut command = local_command("copilot")?;
    clear_copilot_env(&mut command);
    command.env("COPILOT_HOME", home);
    let mut probe = Command::new(command.get_program());
    clear_copilot_env(&mut probe);
    probe
        .env_remove("COPILOT_PROVIDER_API_KEY")
        .env("COPILOT_HOME", home)
        .env("COPILOT_AUTO_UPDATE", "false")
        .env("COPILOT_OFFLINE", "true")
        .arg("--version");
    let expected = format!("GitHub Copilot CLI {version}.");
    if !probe_output(probe, false).is_some_and(|output| output.lines().next() == Some(&expected)) {
        return Err(super::invalid(&format!(
            "Copilot BYOK requires GitHub Copilot CLI {version}"
        )));
    }
    Ok(command)
}

fn codex_probe(path: &Path, args: &[&str], read_stderr: bool) -> Option<String> {
    let mut command = Command::new(path);
    command.envs(codex_http_proxy("http://127.0.0.1:0", ""));
    command
        .args(args)
        .env_remove("CODEX_API_KEY")
        .env_remove("CODEX_ACCESS_TOKEN")
        .env_remove("OPENAI_API_KEY");
    probe_output(command, read_stderr)
}

pub(super) fn probe_output(mut command: Command, read_stderr: bool) -> Option<String> {
    command
        .stdin(Stdio::null())
        .stdout(if read_stderr {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stderr(if read_stderr {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    let mut child = command.spawn().ok()?;
    let pipe: Box<dyn Read + Send> = if read_stderr {
        Box::new(child.stderr.take().expect("probe stderr is piped"))
    } else {
        Box::new(child.stdout.take().expect("probe stdout is piped"))
    };
    const LIMIT: u64 = 4096;
    let deadline = Instant::now() + Duration::from_secs(3);
    let (send, recv) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if pipe.take(LIMIT).read_to_end(&mut bytes).is_ok() && bytes.len() < LIMIT as usize {
            let _ = send.send(bytes);
        }
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(POLL),
            _ => {
                kill_and_wait(&mut child);
                return None;
            }
        }
    };
    if !status.success() {
        return None;
    }
    let bytes = recv
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()?;
    String::from_utf8(bytes).ok()
}

pub(super) fn codex_http_proxy<'a>(
    base: &'a str,
    no_proxy: &'a str,
) -> [(&'static str, &'a str); 8] {
    [
        ("HTTP_PROXY", base),
        ("HTTPS_PROXY", base),
        ("ALL_PROXY", base),
        ("http_proxy", base),
        ("https_proxy", base),
        ("all_proxy", base),
        ("NO_PROXY", no_proxy),
        ("no_proxy", no_proxy),
    ]
}

pub(super) enum ProxyMode<'a> {
    Automatic,
    Service(crate::service::Profile),
    Owned {
        stateless: bool,
        mcp: bool,
        wire_debug: Option<&'a Path>,
    },
}

pub(super) fn run(
    agent: super::Agent,
    config: Option<&Path>,
    upstream: &str,
    port: u16,
    mode: ProxyMode<'_>,
    terminal: Option<super::terminal::TerminalState>,
    prepare_agent: impl FnOnce(
        SocketAddr,
    ) -> Result<
        (Command, Option<crate::agent_config::ProjectRoute>),
        TokenFoldError,
    >,
) -> Result<i32, TokenFoldError> {
    let client_usage = if matches!(agent, super::Agent::Codex | super::Agent::Copilot) {
        "provider"
    } else {
        super::UNCOMPRESSED_CLIENT_USAGE
    };
    let interrupted = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&interrupted);
    ctrlc::set_handler(move || signal.store(true, Ordering::SeqCst))
        .map_err(|_| internal("could not install launcher shutdown handler"))?;
    let bind = format!("127.0.0.1:{port}");
    let shutdown = SHUTDOWN_SECS.to_string();
    let mut options: Vec<OsString> = [
        "--launch-stdio",
        "--bind",
        &bind,
        "--upstream",
        upstream,
        "--client-usage",
        client_usage,
        "--shutdown-timeout-secs",
        &shutdown,
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    if let Some(config) = config {
        options.extend([OsString::from("--config"), config.as_os_str().to_owned()]);
    }
    if agent == super::Agent::Copilot {
        options.extend(["--no-compress".into(), "--no-env-proxy".into()]);
    }
    if agent.cloud().is_some()
        || matches!(
            agent,
            super::Agent::Grok | super::Agent::Droid | super::Agent::Hermes
        )
    {
        options.push("--no-env-proxy".into());
    }
    if agent == super::Agent::Gemini {
        options.extend(["--upstream-provider".into(), "gemini".into()]);
    }
    if upstream.starts_with("http://") {
        options.push("--insecure-upstream".into());
    }
    if let ProxyMode::Owned {
        wire_debug: Some(dir),
        ..
    } = mode
    {
        options.extend([
            OsString::from("--debug-dump-dir"),
            dir.as_os_str().to_owned(),
        ]);
    }
    let stateless = matches!(
        mode,
        ProxyMode::Owned {
            stateless: true,
            ..
        }
    );
    // The proxy and agent inherit the same per-launch key. It never goes into argv or the registry.
    let mcp_token = if matches!(mode, ProxyMode::Owned { mcp: true, .. }) {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|_| internal("could not create launcher MCP token"))?;
        options.push("--mcp-http".into());
        Some(hex_sha256(&bytes))
    } else {
        None
    };
    if stateless {
        options.push("--stateless".into());
    }
    let borrowed = match mode {
        ProxyMode::Owned { .. } => None,
        ProxyMode::Automatic => super::reuse::find(port, upstream, &options),
        ProxyMode::Service(profile) => {
            Some(super::reuse::find_service(profile).ok_or_else(|| {
                super::invalid(
                    "the matching Claude service is not ready; run service ensure --profile claude",
                )
            })?)
        }
    };
    if interrupted.load(Ordering::SeqCst) {
        return Ok(130);
    }
    let mut owned = None;
    let address = if let Some(address) = borrowed {
        eprintln!("Reusing Tokenfold proxy at {address}");
        address
    } else {
        if matches!(agent, super::Agent::Claude | super::Agent::Codex) {
            options.push("--launch-long-history".into());
        }
        let mut proxy = OwnedProxy(start_proxy(&options, agent, mcp_token.as_deref())?);
        let Some(address) = proxy.ready(upstream, port, stateless, agent, &interrupted)? else {
            return Ok(130);
        };
        owned = Some(proxy);
        address
    };
    if interrupted.load(Ordering::SeqCst) {
        return Ok(130);
    }
    let (mut command, route) = prepare_agent(address)?;
    if let Some(token) = mcp_token {
        command.env(super::MCP_TOKEN_ENV, token);
    }
    let result = (|| {
        let mut agent = command.spawn()?;
        let result = supervise(
            &mut agent,
            owned.as_mut().map(|proxy| &mut proxy.0),
            &interrupted,
        );
        let forced = !matches!(agent.try_wait(), Ok(Some(_)));
        if forced {
            kill_and_wait(&mut agent);
        }
        if let Some(terminal) = terminal
            && (forced || result.is_err() || interrupted.load(Ordering::SeqCst))
        {
            terminal.restore();
        }
        result
    })();
    if let Some(route) = route {
        route.restore()?;
    }
    result
}

fn start_proxy(
    options: &[OsString],
    agent: super::Agent,
    mcp_token: Option<&str>,
) -> Result<Child, TokenFoldError> {
    let exe = format!("tokenfold-proxy{}", env::consts::EXE_SUFFIX);
    let path = env::current_exe()
        .ok()
        .map(|exe_path| exe_path.with_file_name(&exe))
        .filter(|sibling| sibling.is_file())
        .or_else(|| crate::find_on_path(&exe))
        .ok_or_else(|| {
            TokenFoldError::ConfigError(
                "native tokenfold-proxy executable not found beside tokenfold or on PATH".into(),
            )
        })?;
    let mut command = Command::new(path);
    if matches!(
        agent,
        super::Agent::Grok | super::Agent::Droid | super::Agent::Hermes
    ) {
        for key in [
            "OPENAI_API_KEY",
            "XAI_API_KEY",
            "FACTORY_API_KEY",
            "TOKENFOLD_DROID_API_KEY",
            "TOKENFOLD_HERMES_API_KEY",
        ] {
            command.env_remove(key);
        }
    }
    if let Some(token) = mcp_token {
        command.env("TOKENFOLD_PROXY_TOKEN", token);
    }
    if agent == super::Agent::Copilot {
        clear_copilot_env(&mut command);
        command.env(LAUNCH_COPILOT_ENV, "1");
    } else {
        command.env_remove(LAUNCH_COPILOT_ENV);
    }
    if let Some(backend) = agent.cloud() {
        command.env(LAUNCH_CLAUDE_CLOUD_ENV, backend);
        for key in [
            "ANTHROPIC_FOUNDRY_API_KEY",
            "ANTHROPIC_FOUNDRY_AUTH_TOKEN",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_API_KEY",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "AZURE_CLIENT_SECRET",
        ] {
            command.env_remove(key);
        }
    } else {
        command.env_remove(LAUNCH_CLAUDE_CLOUD_ENV);
    }
    if agent == super::Agent::Codex {
        command.env(LAUNCH_CODEX_API_ENV, "1");
    } else {
        command.env_remove(LAUNCH_CODEX_API_ENV);
    }
    Ok(command
        .args(options)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?)
}

fn supervise(
    agent: &mut Child,
    mut proxy: Option<&mut Child>,
    interrupted: &AtomicBool,
) -> Result<i32, TokenFoldError> {
    loop {
        if interrupted.load(Ordering::SeqCst) {
            return Ok(130);
        }
        if let Some(status) = agent.try_wait()? {
            return Ok(exit_code(status));
        }
        if let Some(proxy) = proxy.as_mut()
            && proxy.try_wait()?.is_some()
        {
            return Err(internal("owned proxy exited while the agent was running"));
        }
        thread::sleep(POLL);
    }
}

fn exit_code(status: ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    status.code().unwrap_or(1)
}

fn internal(message: &str) -> TokenFoldError {
    TokenFoldError::InternalError(message.into())
}

struct OwnedProxy(Child);

impl OwnedProxy {
    fn ready(
        &mut self,
        upstream: &str,
        port: u16,
        stateless: bool,
        agent: super::Agent,
        interrupted: &AtomicBool,
    ) -> Result<Option<std::net::SocketAddr>, TokenFoldError> {
        let stdout = self.0.stdout.take().expect("launcher owns a stdout pipe");
        let (send, recv) = mpsc::channel();
        thread::spawn(move || {
            let mut line = Vec::new();
            if BufReader::new(stdout.take(MAX_RECORD_BYTES))
                .read_until(b'\n', &mut line)
                .is_ok()
                && line.ends_with(b"\n")
            {
                let record = serde_json::from_slice::<ProxyRun>(&line).ok();
                let _ = send.send(record);
            }
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        let run = loop {
            if interrupted.load(Ordering::SeqCst) {
                return Ok(None);
            }
            match recv.recv_timeout(POLL) {
                Ok(Some(run)) => break run,
                Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => continue,
                _ => return Err(internal("owned proxy did not report readiness")),
            }
        };
        if run.bind.ip() != Ipv4Addr::LOCALHOST
            || run.bind.port() == 0
            || (port != 0 && run.bind.port() != port)
            || run.identity.service != "tokenfold-proxy"
            || run.identity.version != env!("CARGO_PKG_VERSION")
            || run.identity.pid != self.0.id()
            || run.identity.instance_id.is_empty()
            || run.identity.upstream_sha256 != hex_sha256(upstream.as_bytes())
            || run.identity.reusable
            || run.identity.uncompressed_client_usage
                == matches!(agent, super::Agent::Codex | super::Agent::Copilot)
            || run.identity.codex_api_key_only != (agent == super::Agent::Codex)
            || run.identity.copilot_passthrough != (agent == super::Agent::Copilot)
            || run.identity.claude_cloud.as_deref() != agent.cloud()
            || (stateless && run.identity.registered)
            || self.0.try_wait()?.is_some()
        {
            return Err(internal("owned proxy identity did not match the launch"));
        }
        Ok(Some(run.bind))
    }
}

impl Drop for OwnedProxy {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(SHUTDOWN_SECS + 1);
        loop {
            match self.0.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => thread::sleep(POLL),
                _ => break,
            }
        }
        kill_and_wait(&mut self.0);
    }
}

fn kill_and_wait(child: &mut Child) {
    if child.kill().is_ok() {
        let _ = child.wait();
    }
}
