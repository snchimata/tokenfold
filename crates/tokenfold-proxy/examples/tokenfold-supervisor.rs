//! Disposable scheduled-action probe, not an installed service or a general command runner.
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Read},
    net::{Ipv4Addr, SocketAddr},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};
use tokenfold_core::{
    proxy_registry::{MAX_RECORD_BYTES, ProxyRun},
    retrieval_store::hex_sha256,
};

const UPSTREAM: &str = "http://127.0.0.1:1";

fn ready(child: &mut Child, bind: SocketAddr) -> bool {
    let output = child.stdout.take().expect("piped stdout");
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut line = Vec::new();
        if BufReader::new(output.take(MAX_RECORD_BYTES))
            .read_until(b'\n', &mut line)
            .is_ok()
            && line.ends_with(b"\n")
            && let Ok(run) = serde_json::from_slice::<ProxyRun>(&line)
        {
            let _ = tx.send(run);
        }
    });
    rx.recv_timeout(Duration::from_secs(15)).is_ok_and(|run| {
        run.bind == bind
            && run.identity.pid == child.id()
            && run.identity.service == "tokenfold-proxy"
            && run.identity.version == env!("CARGO_PKG_VERSION")
            && run.identity.upstream_sha256 == hex_sha256(UPSTREAM.as_bytes())
            && !run.identity.registered
            && !run.identity.reusable
    })
}

fn main() -> io::Result<()> {
    let mut args = env::args().skip(1);
    let port = args
        .next()
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|&port| port != 0 && args.next().is_none())
        .ok_or_else(|| io::Error::other("expected one nonzero port"))?;
    let bind = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let exe = env::current_exe()?;
    let dir = exe
        .parent()
        .ok_or_else(|| io::Error::other("missing directory"))?;
    let proxy = dir.join(format!("tokenfold-proxy{}", env::consts::EXE_SUFFIX));
    let config = dir.join("fixture.toml");
    let digest = hex_sha256(&fs::read(&proxy)?);
    for attempt in 0..=1 {
        if attempt > 0 {
            thread::sleep(Duration::from_secs(1));
        }
        if !config.symlink_metadata()?.is_file()
            || config.metadata()?.len() != 0
            || !proxy.symlink_metadata()?.is_file()
            || hex_sha256(&fs::read(&proxy)?) != digest
        {
            return Err(io::Error::other("fixture changed"));
        }
        let mut child = Command::new(&proxy)
            .current_dir(dir)
            .env_clear()
            .envs(env::vars_os().filter(|(key, _)| {
                matches!(
                    key.to_string_lossy().to_ascii_uppercase().as_str(),
                    "SYSTEMROOT" | "TEMP" | "TMP"
                )
            }))
            .env("TOKENFOLD_ANALYTICS_ENABLED", "false")
            .env("TOKENFOLD_DATA_DIR", dir.join("data"))
            .args([
                "--launch-stdio",
                "--stateless",
                "--no-env-proxy",
                "--upstream",
                UPSTREAM,
                "--shutdown-timeout-secs",
                "2",
                "--retrieval-backend",
                "memory",
                "--bind",
                &bind.to_string(),
                "--config",
            ])
            .arg(&config)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        // Child::wait closes stdin unless we take it; EOF is the proxy shutdown signal.
        let _owner = child.stdin.take();
        if !ready(&mut child, bind) {
            let _ = child.kill();
            child.wait()?;
            return Err(io::Error::other("proxy startup failed"));
        }
        if child.wait()?.success() {
            return Ok(());
        }
    }
    Err(io::Error::other("proxy recovery exhausted"))
}
