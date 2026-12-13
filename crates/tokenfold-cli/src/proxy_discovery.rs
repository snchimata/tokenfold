use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};

use tokenfold_core::Preset;
use tokenfold_core::proxy_registry::{
    MAX_RECORD_BYTES, ProxyIdentity, ProxyRun, Registration, read_held_run, read_held_run_in,
    read_registration, registered_ports,
};

#[derive(serde::Serialize)]
pub(super) struct DiscoveredProxy {
    pub(super) bind: SocketAddr,
    pub(super) preset: Preset,
    pub(super) version_matches: bool,
    #[serde(skip)]
    pub(super) dashboard: bool,
}

#[derive(serde::Deserialize)]
struct Health {
    #[serde(flatten)]
    identity: ProxyIdentity,
    #[serde(default)]
    dashboard: bool,
}

pub(super) fn discover() -> Vec<DiscoveredProxy> {
    discover_with_status().0
}

pub(super) fn discover_with_status() -> (Vec<DiscoveredProxy>, serde_json::Value) {
    let ports = registered_ports();
    let mut proxies = Vec::new();
    let mut stale = 0;
    let mut probes = 0;
    for &port in &ports {
        let run = match read_registration(port) {
            Some(Registration::Stale) => {
                stale += 1;
                continue;
            }
            Some(Registration::Held(run))
                if probes < 4 && run.bind.ip().to_canonical().is_loopback() =>
            {
                run
            }
            _ => continue,
        };
        probes += 1;
        if let Some(live) = verified_health(&run, Duration::from_millis(250)) {
            proxies.push(DiscoveredProxy {
                bind: run.bind,
                preset: run.identity.preset,
                version_matches: run.identity.version == env!("CARGO_PKG_VERSION"),
                dashboard: live.dashboard,
            });
        }
    }
    let verified = proxies.len();
    (
        proxies,
        serde_json::json!({
            "verified": verified,
            "stale": stale,
            "unverified": ports.len() - verified - stale,
        }),
    )
}

pub(super) fn still_serving(run: &ProxyRun, timeout: Duration) -> bool {
    verified_health(run, timeout).is_some()
}

fn verified_health(run: &ProxyRun, timeout: Duration) -> Option<Health> {
    // Reject a record replaced, or unlocked, during the health request.
    health(run.bind, timeout).filter(|live| {
        live.identity == run.identity && read_held_run(run.bind.port()).as_ref() == Some(run)
    })
}

pub(super) fn still_serving_in(root: &Path, run: &ProxyRun, timeout: Duration) -> bool {
    health(run.bind, timeout).is_some_and(|live| live.identity == run.identity)
        && read_held_run_in(root, run.bind.port()).as_ref() == Some(run)
}

fn health(addr: SocketAddr, timeout: Duration) -> Option<Health> {
    const MAX_HEAD_BYTES: usize = 4096;
    // Never trust a registry-provided remote destination, even if its lock is held.
    if !addr.ip().to_canonical().is_loopback() {
        return None;
    }
    let deadline = Instant::now() + timeout;
    let remaining = || {
        deadline
            .checked_duration_since(Instant::now())
            .filter(|duration| !duration.is_zero())
    };
    let mut socket = TcpStream::connect_timeout(&addr, remaining()?).ok()?;
    let request = format!("GET /health HTTP/1.1\r\nHost: {addr}\r\n\r\n");
    let mut unwritten = request.as_bytes();
    while !unwritten.is_empty() {
        socket.set_write_timeout(Some(remaining()?)).ok()?;
        match socket.write(unwritten) {
            Ok(n) if n != 0 => unwritten = &unwritten[n..],
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            _ => return None,
        }
    }
    // Leave the write side open while reading; the native ingress owns the response.
    let mut read = |output: &mut [u8]| loop {
        socket.set_read_timeout(Some(remaining()?)).ok()?;
        match socket.read(output) {
            Ok(n) if n != 0 => break Some(n),
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            _ => break None,
        }
    };
    let mut bytes = [0; MAX_HEAD_BYTES + MAX_RECORD_BYTES as usize];
    let mut len = 0;
    let (body_start, body_end) = loop {
        len += read(&mut bytes[len..MAX_HEAD_BYTES])?;
        let mut headers = [httparse::EMPTY_HEADER; 32];
        let mut response = httparse::Response::new(&mut headers);
        match response.parse(&bytes[..len]).ok()? {
            httparse::Status::Partial if len < MAX_HEAD_BYTES => continue,
            httparse::Status::Complete(start) if response.code == Some(200) => {
                let mut length = None;
                for header in response.headers {
                    if header.name.eq_ignore_ascii_case("transfer-encoding") {
                        return None;
                    }
                    if header.name.eq_ignore_ascii_case("content-length") {
                        if length.is_some() || !header.value.iter().all(u8::is_ascii_digit) {
                            return None;
                        }
                        length = Some(
                            std::str::from_utf8(header.value)
                                .ok()?
                                .parse::<usize>()
                                .ok()?,
                        );
                    }
                }
                let length = length.filter(|&n| (1..=MAX_RECORD_BYTES as usize).contains(&n))?;
                break (start, start + length);
            }
            _ => return None,
        }
    };
    while len < body_end {
        len += read(&mut bytes[len..body_end])?;
    }
    remaining()?;
    serde_json::from_slice(&bytes[body_start..body_end]).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    fn read_request(socket: &mut TcpStream, addr: SocketAddr) {
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut request = BufReader::new(socket);
        let mut line = String::new();
        request.read_line(&mut line).unwrap();
        assert_eq!(line, "GET /health HTTP/1.1\r\n");
        let mut has_host = false;
        loop {
            line.clear();
            assert_ne!(request.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            assert!(
                !line.split_once(':').is_some_and(|(name, value)| {
                    name.eq_ignore_ascii_case("connection")
                        && value
                            .split(',')
                            .any(|token| token.trim().eq_ignore_ascii_case("close"))
                }),
                "probe must not request connection close"
            );
            has_host |= line == format!("Host: {addr}\r\n");
        }
        assert!(has_host);
    }

    #[test]
    fn health_reads_a_complete_response_without_waiting_for_peer_close() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let identity = ProxyIdentity::new("test", Preset::Balanced, "test-digest".into(), true);
        let json = serde_json::to_string(&identity).unwrap();
        let (complete, wait) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            read_request(&mut socket, addr);
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{json}",
                json.len()
            )
            .unwrap();
            // Keep the server side open until the probe has returned.
            wait.recv_timeout(Duration::from_secs(2)).unwrap();
        });
        let result = health(addr, Duration::from_secs(1));
        let _ = complete.send(());
        server.join().unwrap();
        assert_eq!(result.map(|live| live.identity), Some(identity));
    }

    #[test]
    fn health_accepts_the_fixed_native_response_only() {
        let identity = ProxyIdentity::new("test", Preset::Balanced, "test-digest".into(), true);
        let json = serde_json::to_string(&identity).unwrap();
        for fixed_length in [true, false] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let json = json.clone();
            let (complete, wait) = std::sync::mpsc::channel();
            let server = std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                read_request(&mut socket, addr);
                if fixed_length {
                    write!(
                        socket,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{json}",
                        json.len()
                    )
                    .unwrap();
                } else {
                    socket
                        .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")
                        .unwrap();
                    // The probe can reject the complete head before reading any chunks.
                    let body = format!("{:x}\r\n{json}\r\n0\r\n\r\n", json.len());
                    if let Err(error) = socket.write_all(body.as_bytes()) {
                        assert!(
                            matches!(
                                error.kind(),
                                ErrorKind::BrokenPipe | ErrorKind::ConnectionReset
                            ),
                            "{error}"
                        );
                    }
                }
                // Test the framing, not whether an immediate TCP close delivers it.
                wait.recv_timeout(Duration::from_secs(2)).unwrap();
            });
            let result = health(addr, Duration::from_secs(1));
            let _ = complete.send(());
            server.join().unwrap();
            assert_eq!(
                result.map(|live| live.identity),
                fixed_length.then(|| identity.clone())
            );
        }
    }

    #[test]
    fn health_head_and_body_share_one_probe_deadline() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            read_request(&mut socket, addr);
            let identity = ProxyIdentity::new("test", Preset::Balanced, "test-digest".into(), true);
            let body = serde_json::to_vec(&identity).unwrap();
            // Each delay is shorter than the probe budget, but together they exceed it.
            std::thread::sleep(Duration::from_millis(110));
            let _ = write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            std::thread::sleep(Duration::from_millis(150));
            let _ = socket.write_all(&body);
        });
        assert!(health(addr, Duration::from_millis(200)).is_none());
        server.join().unwrap();
    }
}
