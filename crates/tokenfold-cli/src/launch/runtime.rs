use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
use std::{env, thread};

use tokenfold_core::TokenFoldError;
use tokenfold_core::proxy_registry::{MAX_RECORD_BYTES, ProxyRun};
use tokenfold_core::retrieval_store::hex_sha256;
use tokenfold_core::transforms::redaction::contains_secret;

const POLL: Duration = Duration::from_millis(50);
const SHUTDOWN_SECS: u64 = 3;

pub(super) fn upstream(raw: &str) -> Result<String, TokenFoldError> {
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

pub(super) fn claude_command() -> Result<Command, TokenFoldError> {
    for backend in [
        "CLAUDE_CODE_USE_ANTHROPIC_AWS",
        "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
        "CLAUDE_CODE_USE_MANTLE",
    ] {
        if env::var_os(backend)
            .is_some_and(|value| !value.is_empty() && value != "0" && value != "false")
        {
            return Err(super::invalid(
                "this Claude cloud backend does not use ANTHROPIC_BASE_URL; direct Claude API mode is required",
            ));
        }
    }
    let exe = format!("claude{}", env::consts::EXE_SUFFIX);
    let path = crate::find_on_path(&exe).ok_or_else(|| {
        TokenFoldError::ConfigError("native Claude Code executable not found on PATH".into())
    })?;
    let mut command = Command::new(path);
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
    Ok(command)
}

pub(super) fn run(
    mut agent: Command,
    config: Option<&Path>,
    upstream: &str,
    port: u16,
    stateless: bool,
) -> Result<i32, TokenFoldError> {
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
        super::CLAUDE_CLIENT_USAGE,
        "--shutdown-timeout-secs",
        &shutdown,
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    if let Some(config) = config {
        options.extend([OsString::from("--config"), config.as_os_str().to_owned()]);
    }
    if upstream.starts_with("http://") {
        options.push("--insecure-upstream".into());
    }
    if stateless {
        options.push("--stateless".into());
    }
    let borrowed = if stateless {
        None
    } else {
        super::reuse::find(port, upstream, &options)
    };
    if interrupted.load(Ordering::SeqCst) {
        return Ok(130);
    }
    let mut owned = None;
    let address = if let Some(address) = borrowed {
        eprintln!("Reusing Tokenfold proxy at {address}");
        address
    } else {
        let mut proxy = OwnedProxy(start_proxy(&options)?);
        let Some(address) = proxy.ready(upstream, port, stateless, &interrupted)? else {
            return Ok(130);
        };
        owned = Some(proxy);
        address
    };
    if interrupted.load(Ordering::SeqCst) {
        return Ok(130);
    }
    let mut agent = agent
        .env("ANTHROPIC_BASE_URL", format!("http://{address}"))
        .spawn()?;
    let result = supervise(
        &mut agent,
        owned.as_mut().map(|proxy| &mut proxy.0),
        &interrupted,
    );
    if !matches!(agent.try_wait(), Ok(Some(_))) {
        kill_and_wait(&mut agent);
    }
    result
}

fn start_proxy(options: &[OsString]) -> Result<Child, TokenFoldError> {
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
    Ok(Command::new(path)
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
            || !run.identity.uncompressed_client_usage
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
