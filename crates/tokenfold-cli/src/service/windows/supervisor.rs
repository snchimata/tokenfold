//! The scheduled action owns one private proxy, with one recovery after a crash.
use super::{Installation, TokenFoldError, problem};
use std::{
    env,
    io::{BufRead, BufReader, Read},
    net::{Ipv4Addr, SocketAddr},
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};
use tokenfold_core::proxy_registry::{MAX_RECORD_BYTES, ProxyRun};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const BIND: SocketAddr = SocketAddr::V4(std::net::SocketAddrV4::new(Ipv4Addr::LOCALHOST, 8787));

fn startup_matches(output: impl Read, pid: u32) -> bool {
    let mut line = Vec::new();
    BufReader::new(output.take(MAX_RECORD_BYTES))
        .read_until(b'\n', &mut line)
        .is_ok()
        && line.ends_with(b"\n")
        && serde_json::from_slice::<ProxyRun>(&line).is_ok_and(|run| {
            run.bind == BIND
                && run.identity.pid == pid
                && run.identity.service == "tokenfold-proxy"
                && run.identity.version == env!("CARGO_PKG_VERSION")
                && !run.identity.registered
                && !run.identity.reusable
        })
}

fn ready(child: &mut Child) -> bool {
    let Some(output) = child.stdout.take() else {
        return false;
    };
    let pid = child.id();
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .spawn(move || {
            let _ = tx.send(startup_matches(output, pid));
        })
        .is_ok()
        && rx.recv_timeout(Duration::from_secs(15)) == Ok(true)
}

pub(super) fn supervise(job: &Installation) -> Result<(), TokenFoldError> {
    let dir = job
        .proxy
        .parent()
        .ok_or_else(|| problem("invalid proxy path"))?;
    for attempt in 0..=1 {
        if attempt != 0 {
            thread::sleep(Duration::from_secs(1));
        }
        let files = job.verified_files()?;
        let mut child = Command::new(&job.proxy)
            .current_dir(dir)
            .creation_flags(CREATE_NO_WINDOW)
            .env_clear()
            .envs(env::vars_os().filter(|(key, _)| {
                matches!(
                    key.to_string_lossy().to_ascii_uppercase().as_str(),
                    "SYSTEMROOT" | "TEMP" | "TMP"
                )
            }))
            .arg("--config")
            .arg(&job.config)
            .args([
                "--bind",
                &BIND.to_string(),
                "--launch-stdio",
                "--stateless",
                "--no-env-proxy",
                "--shutdown-timeout-secs",
                "2",
                "--retrieval-backend",
                "memory",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| problem("could not launch proxy"))?;
        // Keep the sole writer outside Child::wait. Task termination closes it,
        // signalling EOF even if the supervisor never runs another instruction.
        let owner = child.stdin.take();
        if owner.is_none() || !ready(&mut child) {
            drop(owner);
            if child.kill().is_ok() {
                let _ = child.wait();
            }
            return Err(problem("proxy startup failed"));
        }
        drop(files);
        if child
            .wait()
            .map_err(|_| problem("proxy wait failed"))?
            .success()
        {
            return Ok(());
        }
    }
    Err(problem("proxy recovery exhausted"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokenfold_core::{Preset, proxy_registry::ProxyIdentity};

    #[test]
    fn readiness_requires_our_private_child_and_complete_bounded_record() {
        let mut run = ProxyRun {
            bind: BIND,
            identity: ProxyIdentity::new(
                env!("CARGO_PKG_VERSION"),
                Preset::Balanced,
                "fixture".into(),
                false,
            ),
        };
        let pid = run.identity.pid;
        let matches = |run: &ProxyRun| {
            let line = format!("{}\n", serde_json::to_string(run).unwrap());
            startup_matches(line.as_bytes(), pid)
        };
        assert!(matches(&run));
        let partial = serde_json::to_vec(&run).unwrap();
        assert!(!startup_matches(&partial[..], pid));
        run.bind.set_port(1);
        assert!(!matches(&run));
        run.bind = BIND;
        run.identity.pid ^= 1;
        assert!(!matches(&run));
        run.identity.pid = pid;
        run.identity.registered = true;
        assert!(!matches(&run));
        run.identity.registered = false;
        run.identity.reusable = true;
        assert!(!matches(&run));
        run.identity.reusable = false;
        run.identity.version.push('x');
        assert!(!matches(&run));
        run.identity.version = env!("CARGO_PKG_VERSION").into();
        run.identity.instance_id = "x".repeat(MAX_RECORD_BYTES as usize);
        assert!(!matches(&run));
    }
}
