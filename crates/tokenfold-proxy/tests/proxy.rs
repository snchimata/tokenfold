//! Black-box tests against the compiled `tokenfold-proxy` binary, covering the proxy's four
//! release criteria: compression on provider passthrough, unbuffered SSE, conflicting-framing
//! rejection, and no credential leakage into logs.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[path = "../../../tests/fixtures/sdk-prepare/provider_parity.rs"]
mod provider_parity;
#[path = "../../../tests/fixtures/sdk-prepare/provider_prose.rs"]
mod provider_prose;

use tiny_http::{Header, Response, StatusCode};
use tokenfold_core::measurement::{
    CompletionState, MeasurementEvent, ModelResolution, UsageDisposition, opaque_id,
};

const LEGACY_ENVELOPE: &[&str] = &["--cache-mode", "token", "--envelope-minify"];

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tokenfold-proxy")
}

#[test]
#[ignore = "requires the distribution proxy path from qualify-transport.py"]
fn distribution_proxy_matches_embedded_binary_path() {
    let expected = std::env::var_os("TOKENFOLD_TEST_DISTRIBUTION_PROXY").unwrap();
    assert_eq!(
        std::fs::canonicalize(bin()).unwrap(),
        std::fs::canonicalize(expected).unwrap()
    );
}

fn free_addr() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    addr.to_string()
}

fn unique_temp_path(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "tokenfold_proxy_test_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

/// Waits for the proxy's startup line and returns the address it reports actually binding.
///
/// Reading the bound address back from the child (rather than guessing a free port up front) is
/// what makes concurrent test runs safe: the kernel's assignment cannot be stolen in between.
fn wait_for_bind_addr(stderr: &Arc<Mutex<String>>) -> String {
    const PREFIX: &str = "tokenfold-proxy listening on ";
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let snapshot = stderr.lock().unwrap().clone();
        if let Some(addr) = snapshot.lines().find_map(|line| {
            line.strip_prefix(PREFIX)
                .and_then(|rest| rest.split(" -> ").next())
                .map(str::to_string)
        }) {
            return addr;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "proxy never reported a bound address; stderr was:\n{snapshot}"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

fn wait_ready(addr: &str) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if ureq::get(format!("http://{addr}/livez")).call().is_ok() {
            return;
        }
        if std::time::Instant::now() > deadline {
            panic!("proxy at {addr} never became ready");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

struct ProxyProcess {
    child: Child,
    addr: String,
    stderr: Arc<Mutex<String>>,
    scratch_registry: Option<std::path::PathBuf>,
}

impl ProxyProcess {
    fn start(upstream: &str, extra_args: &[&str]) -> Self {
        Self::start_with_env(upstream, extra_args, &[])
    }

    fn start_with_env(upstream: &str, extra_args: &[&str], envs: &[(&str, &str)]) -> Self {
        Self::start_in_dir(upstream, extra_args, envs, None)
    }

    fn start_in_dir(
        upstream: &str,
        extra_args: &[&str],
        envs: &[(&str, &str)],
        cwd: Option<&std::path::Path>,
    ) -> Self {
        // Let the kernel pick the port and read back what it actually bound. Picking a port here
        // and releasing it was a race: the proxy then had to re-bind a port that was free only
        // momentarily, and under parallel runs two proxies could take the same one, leaving a test
        // talking to a sibling's proxy (or to nothing) while `wait_ready` was satisfied by it.
        let mut cmd = Command::new(bin());
        let scratch_data = unique_temp_path("isolated_data");
        if let Some(cwd) = cwd {
            cmd.current_dir(cwd);
        }
        cmd.args([
            "--upstream",
            upstream,
            "--bind",
            "127.0.0.1:0",
            "--insecure-upstream",
        ]);
        cmd.args(extra_args)
            .env_remove("TOKENFOLD_PROXY_TOKEN")
            .env_remove("TOKENFOLD_PROXY_ATTRIBUTION")
            .env_remove("TOKENFOLD_PROXY_RPM")
            .env_remove("TOKENFOLD_PROXY_TPM")
            .env_remove("TOKENFOLD_PROXY_RESPONSE_CACHE")
            .env_remove("TOKENFOLD_PROXY_BUDGET_USD")
            .env_remove("TOKENFOLD_PROXY_BUDGET_PERIOD")
            .env_remove("TOKENFOLD_PROXY_BUDGET_ESTIMATED_BASIS")
            .env_remove("TOKENFOLD_PROXY_MODEL_ROUTES")
            .env_remove("TOKENFOLD_PROXY_ENFORCE_MODEL_ROUTES")
            .env_remove("TOKENFOLD_LOG")
            .env_remove("TOKENFOLD_PROXY_LOG_FILE")
            .env_remove("TOKENFOLD_PROXY_RECEIPTS_DIR")
            .env_remove("TOKENFOLD_PROXY_DEBUG_DUMP_DIR")
            .env_remove("TOKENFOLD_PROXY_ROUTE")
            .env_remove("TOKENFOLD_PROXY_ALLOW_CLIENT_UPSTREAM")
            .env_remove("TOKENFOLD_PROXY_ROUTE_HEADER")
            .env_remove("TOKENFOLD_PROXY_UPSTREAM_PROVIDER")
            .env_remove("TOKENFOLD_PROXY_CA_BUNDLE")
            .env_remove("SSL_CERT_FILE")
            .env_remove("SSL_CERT_DIR")
            .env_remove("TOKENFOLD_PROXY_OUTPUT_STEERING")
            .env_remove("TOKENFOLD_PROXY_OUTPUT_HOLDOUT")
            .env_remove("TOKENFOLD_PROXY_CACHE_MODE")
            .env_remove("TOKENFOLD_PROXY_ENVELOPE_MINIFY")
            .env_remove("TOKENFOLD_PROXY_UPSTREAM_TIMEOUT_SECS")
            .env_remove("TOKENFOLD_PROXY_CONNECT_TIMEOUT_SECS")
            .env_remove("TOKENFOLD_PROXY_RESPONSE_TIMEOUT_SECS")
            .env_remove("TOKENFOLD_PROXY_STREAM_TIMEOUT_SECS")
            .env_remove("TOKENFOLD_PROXY_UPSTREAM_POOL_MAX_IDLE")
            .env_remove("TOKENFOLD_PROXY_UPSTREAM_POOL_MAX_IDLE_PER_HOST")
            .env_remove("TOKENFOLD_PROXY_RETRY_MAX_ATTEMPTS")
            .env_remove("TOKENFOLD_PROXY_STATELESS")
            .env_remove("TOKENFOLD_PROXY_IDLE_EXIT_SECS")
            .env_remove("TOKENFOLD_CONFIG")
            .env_remove("TOKENFOLD_DATA_DIR")
            .env_remove("TOKENFOLD_ANALYTICS_LEDGER_DB")
            .env_remove("TOKENFOLD_RETRIEVAL_TTL_SECONDS")
            .env_remove("TOKENFOLD_RETRIEVAL_MAX_STORE_BYTES")
            .env_remove("TOKENFOLD_RETRIEVAL_GC_INTERVAL_SECS")
            .env_remove("TOKENFOLD_RETRIEVAL_STORE_PATH")
            .env_remove("TOKENFOLD_RETRIEVAL_BACKEND")
            .env("XDG_DATA_HOME", &scratch_data)
            .env("TOKENFOLD_ANALYTICS_RETENTION_DAYS", "36500")
            .env("TOKENFOLD_ANALYTICS_ENABLED", "false");
        for (key, value) in envs {
            cmd.env(key, value);
        }
        let mut proxy = Self::spawn_configured(cmd);
        if !envs
            .iter()
            .any(|(key, _)| matches!(*key, "TOKENFOLD_DATA_DIR" | "XDG_DATA_HOME"))
        {
            let port = proxy.addr.parse::<std::net::SocketAddr>().unwrap().port();
            proxy.scratch_registry = Some(
                scratch_data
                    .join("tokenfold")
                    .join("run")
                    .join(format!("proxy-{port}.json")),
            );
        }
        proxy
    }

    fn spawn_configured(mut cmd: Command) -> Self {
        cmd.stdout(Stdio::null()).stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("spawn tokenfold-proxy");
        let stderr_pipe = child.stderr.take().unwrap();
        let stderr = Arc::new(Mutex::new(String::new()));
        let captured = stderr.clone();
        thread::spawn(move || {
            let reader = BufReader::new(stderr_pipe);
            for line in reader.lines().map_while(Result::ok) {
                let mut buf = captured.lock().unwrap();
                buf.push_str(&line);
                buf.push('\n');
            }
        });
        let addr = wait_for_bind_addr(&stderr);
        wait_ready(&addr);
        ProxyProcess {
            child,
            addr,
            stderr,
            scratch_registry: None,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    fn stderr_snapshot(&self) -> String {
        self.stderr.lock().unwrap().clone()
    }
}

#[test]
fn upstream_tls_combines_bundle_and_platform_roots_and_still_checks_hostname() {
    fn accept_connect(socket: &mut (impl Read + Write), authority: &str) -> std::io::Result<bool> {
        let mut reader = BufReader::new(socket);
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Ok(false);
        }
        assert_eq!(line, format!("CONNECT {authority} HTTP/1.1\r\n"));
        loop {
            line.clear();
            if reader.read_line(&mut line)? == 0 {
                return Ok(false);
            }
            if line == "\r\n" {
                break;
            }
        }
        reader
            .get_mut()
            .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")?;
        reader.get_mut().flush()?;
        Ok(true)
    }
    fn serve_tls_provider(
        mut stream: impl Read + Write,
        body_read: std::sync::mpsc::Receiver<()>,
    ) -> std::io::Result<bool> {
        let mut reader = BufReader::new(&mut stream);
        let mut line = String::new();
        if !matches!(reader.read_line(&mut line), Ok(n) if n > 0) {
            return Ok(false);
        }
        assert_eq!(line, "GET /v1/models HTTP/1.1\r\n");
        loop {
            line.clear();
            if reader.read_line(&mut line)? == 0 || line == "\r\n" {
                break;
            }
        }
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")?;
        stream.flush()?;
        body_read
            .recv_timeout(Duration::from_secs(3))
            .map_err(std::io::Error::other)?;
        Ok(true)
    }
    let test_ca = || {
        let mut params = rcgen::CertificateParams::default();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        rcgen::CertifiedIssuer::self_signed(params, rcgen::KeyPair::generate().unwrap()).unwrap()
    };
    let ca = test_ca();
    let ca_file = unique_temp_path("tls_ca");
    let bundle_file = unique_temp_path("tls_bundle");
    let unrelated_file = unique_temp_path("tls_unrelated_ca");
    let unrelated = test_ca().pem();
    std::fs::write(&ca_file, ca.pem()).unwrap();
    std::fs::write(&unrelated_file, &unrelated).unwrap();
    std::fs::write(&bundle_file, format!("{unrelated}{}", ca.pem())).unwrap();
    let ca_path = ca_file.to_str().unwrap();
    let bundle_path = bundle_file.to_str().unwrap();
    let unrelated_path = unrelated_file.to_str().unwrap();
    let tls_for = |hostname: &str| {
        let key = rcgen::KeyPair::generate().unwrap();
        let leaf = rcgen::CertificateParams::new(vec![hostname.into()])
            .unwrap()
            .signed_by(&key, &ca)
            .unwrap();
        rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
            )
            .unwrap()
    };

    for (hostname, custom, system, routed, connect, accepted) in [
        ("127.0.0.1", None, unrelated_path, false, None, false),
        (
            "127.0.0.1",
            Some(bundle_path),
            unrelated_path,
            false,
            None,
            true,
        ),
        ("127.0.0.1", Some(unrelated_path), ca_path, true, None, true),
        (
            "wrong.invalid",
            Some(ca_path),
            unrelated_path,
            false,
            None,
            false,
        ),
        (
            "127.0.0.1",
            Some(ca_path),
            unrelated_path,
            false,
            Some("http"),
            true,
        ),
        (
            "wrong.invalid",
            Some(ca_path),
            unrelated_path,
            false,
            Some("http"),
            false,
        ),
        (
            "127.0.0.1",
            Some(ca_path),
            unrelated_path,
            false,
            Some("https"),
            true,
        ),
        (
            "wrong.invalid",
            Some(ca_path),
            unrelated_path,
            false,
            Some("https"),
            false,
        ),
        (
            "p42-origin.invalid",
            Some(ca_path),
            unrelated_path,
            false,
            Some("nested"),
            true,
        ),
        (
            "wrong.invalid",
            Some(ca_path),
            unrelated_path,
            false,
            Some("nested"),
            false,
        ),
    ] {
        let nested = connect == Some("nested");
        let tls_config = tls_for(if nested { "127.0.0.1" } else { hostname });
        let origin_tls = nested.then(|| tls_for(hostname));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let scheme = if connect == Some("https") {
            "http"
        } else {
            "https"
        };
        let authority = if nested {
            "p42-origin.invalid:443".into()
        } else {
            addr.to_string()
        };
        let base = format!("{scheme}://{authority}");
        let gateway = connect.map(|transport| {
            let transport = if nested { "https" } else { transport };
            format!("{transport}://{addr}")
        });
        let route = format!("/v1={base}");
        let mut args = vec!["--workers", "1", "--upstream-timeout-secs", "2"];
        if let Some(bundle) = custom {
            args.extend(["--ca-bundle", bundle]);
        }
        if let Some(gateway) = &gateway {
            args.extend(["--http-proxy", gateway]);
        }
        let default = if routed {
            args.extend(["--route", &route]);
            "https://127.0.0.1:1"
        } else {
            &base
        };
        let proxy = ProxyProcess::start_with_env(
            default,
            &args,
            &[
                ("SSL_CERT_FILE", system),
                ("SSL_CERT_DIR", ""),
                ("NO_PROXY", "127.0.0.1"),
            ],
        );
        let (body_read, wait_for_body_read) = std::sync::mpsc::channel();
        let provider = thread::spawn(move || -> std::io::Result<bool> {
            listener.set_nonblocking(true)?;
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => return Err(error),
                }
            };
            socket.set_nonblocking(false)?;
            socket.set_read_timeout(Some(Duration::from_secs(3)))?;
            socket.set_write_timeout(Some(Duration::from_secs(3)))?;
            if connect == Some("http") && !accept_connect(&mut socket, &authority)? {
                return Ok(false);
            }
            let connection = rustls::ServerConnection::new(Arc::new(tls_config)).unwrap();
            let mut stream = rustls::StreamOwned::new(connection, socket);
            if (connect == Some("https") || nested)
                && !accept_connect(&mut stream, &authority).unwrap_or(false)
            {
                return Ok(false);
            }
            if let Some(origin_tls) = origin_tls {
                let provider_tls = rustls::ServerConnection::new(Arc::new(origin_tls)).unwrap();
                return serve_tls_provider(
                    rustls::StreamOwned::new(provider_tls, stream),
                    wait_for_body_read,
                );
            }
            serve_tls_provider(stream, wait_for_body_read)
        });
        let client: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into();
        let response = client.get(proxy.url("/v1/models")).call().unwrap();
        let expected_status = if accepted { 200 } else { 502 };
        if response.status() != expected_status {
            drop(body_read);
            panic!(
                "hostname={hostname}, configured bundle={}, routed={routed}, CONNECT={connect:?}, status={}, expected={expected_status}, provider={:?}: {}",
                custom.is_some(),
                response.status(),
                provider.join().unwrap(),
                proxy.stderr_snapshot()
            );
        }
        if accepted {
            assert_eq!(body_text(response), "ok");
            body_read.send(()).unwrap();
        }
        assert_eq!(provider.join().unwrap().unwrap(), accepted);
    }
    std::fs::remove_file(ca_file).unwrap();
    std::fs::remove_file(bundle_file).unwrap();
    std::fs::remove_file(unrelated_file).unwrap();
}

#[test]
fn outbound_proxy_explicit_connect_is_only_for_provider_traffic() {
    let gateway = TcpListener::bind("127.0.0.1:0").unwrap();
    gateway.set_nonblocking(true).unwrap();
    let proxy_url = format!("http://fixture:secret@{}", gateway.local_addr().unwrap());
    let proxy = ProxyProcess::start_with_env(
        "http://127.0.0.1:9",
        &[
            "--http-proxy",
            &proxy_url,
            "--no-env-proxy",
            "--upstream-timeout-secs",
            "3",
        ],
        &[("ALL_PROXY", "http://127.0.0.1:1"), ("NO_PROXY", "*")],
    );
    let client: ureq::Agent = ureq::Agent::config_builder().proxy(None).build().into();
    assert_eq!(
        client.get(proxy.url("/readyz")).call().unwrap().status(),
        200
    );
    assert_eq!(
        client.get(proxy.url("/stats")).call().unwrap().status(),
        200
    );
    assert_eq!(
        gateway.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    let (done, done_rx) = std::sync::mpsc::channel();
    let tunnel = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(4);
        let socket = loop {
            match gateway.accept() {
                Ok((socket, _)) => break socket,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(5));
                }
                result => panic!("CONNECT not received: {result:?}"),
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut tunnel = BufReader::new(socket);
        let head = |tunnel: &mut BufReader<TcpStream>| {
            let mut headers = String::new();
            loop {
                let mut line = String::new();
                assert!(tunnel.read_line(&mut line).unwrap() > 0, "{headers}");
                headers.push_str(&line);
                if line == "\r\n" {
                    return headers;
                }
            }
        };
        let connect = head(&mut tunnel);
        assert!(connect.starts_with("CONNECT 127.0.0.1:9 HTTP/1.1\r\n"));
        assert!(connect.contains("Proxy-Authorization: Basic Zml4dHVyZTpzZWNyZXQ=\r\n"));
        tunnel
            .get_mut()
            .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
            .unwrap();
        let provider = head(&mut tunnel);
        assert!(provider.starts_with("GET /v1/models HTTP/1.1\r\n"));
        assert!(
            !provider
                .to_ascii_lowercase()
                .contains("proxy-authorization")
        );
        assert!(!provider.contains("inbound-canary"));
        tunnel
            .get_mut()
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\ntunnel")
            .unwrap();
        done_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    });
    let response = client
        .get(proxy.url("/v1/models"))
        .header("Proxy-Authorization", "Basic inbound-canary")
        .call()
        .unwrap();
    assert_eq!(body_text(response), "tunnel");
    done.send(()).unwrap();
    tunnel.join().unwrap();
}

// Read CONNECT before replying: accepting only once the outer request finishes
// observes a socket whose upstream deadline has already expired.
fn refuse_one_gateway_connect(gateway: TcpListener, authority: String) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(4);
        let socket = loop {
            match gateway.accept() {
                Ok((socket, _)) => break socket,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(5));
                }
                result => panic!("CONNECT not received: {result:?}"),
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        socket
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut reader = BufReader::new(socket);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line, format!("CONNECT {authority} HTTP/1.1\r\n"));
        loop {
            line.clear();
            assert_ne!(
                reader.read_line(&mut line).unwrap(),
                0,
                "incomplete CONNECT"
            );
            if line == "\r\n" {
                break;
            }
        }
        reader.get_mut().write_all(
            b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        ).unwrap();
    })
}

#[test]
fn outbound_proxy_no_env_proxy_bypasses_the_ambient_gateway() {
    let gateway = TcpListener::bind("127.0.0.1:0").unwrap();
    gateway.set_nonblocking(true).unwrap();
    let ambient = format!("http://{}", gateway.local_addr().unwrap());
    let origin = spawn_json_upstream(r#"{"route":"direct"}"#, "application/json");
    let origin = format!("http://{origin}");
    let route = format!("/v1={origin}");
    let proxy = ProxyProcess::start_with_env(
        &origin,
        &[
            "--route",
            &route,
            "--no-env-proxy",
            "--upstream-timeout-secs",
            "2",
        ],
        &[("ALL_PROXY", &ambient), ("NO_PROXY", ""), ("no_proxy", "")],
    );
    let client: ureq::Agent = ureq::Agent::config_builder().proxy(None).build().into();
    let response = client.get(proxy.url("/v1/models")).call().unwrap();
    assert_eq!(body_text(response), r#"{"route":"direct"}"#);
    assert_eq!(
        gateway.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    // Without the opt-out, this routed request really does select the same ambient listener.
    let inherited = ProxyProcess::start_with_env(
        &origin,
        &["--route", &route, "--upstream-timeout-secs", "3"],
        &[("ALL_PROXY", &ambient), ("NO_PROXY", ""), ("no_proxy", "")],
    );
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .build()
        .into();
    let observer = refuse_one_gateway_connect(gateway, origin.trim_start_matches("http://").into());
    let response = client.get(inherited.url("/v1/models")).call().unwrap();
    assert!(!response.status().is_success());
    observer.join().unwrap();
}

#[test]
fn outbound_proxy_refuses_invalid_urls_without_echoing_credentials() {
    for url in [
        "socks5://fixture:private-canary@127.0.0.1:80",
        "http://fixture:private-canary@127.0.0.1:0",
        "http://fixture:private-canary@127.0.0.1:99999",
        "https://fixture:private-canary@127.0.0.1/private",
        "http://fixture:private-canary@127.0.0.1?secret=private-canary",
        "https://fixture:private-canary%40escaped@127.0.0.1:80",
        "fixture:private-canary@127.0.0.1",
    ] {
        let result = Command::new(bin())
            .args(["--upstream", "https://example.invalid", "--http-proxy", url])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.code(), Some(5), "{stderr}");
        assert!(stderr.contains("invalid --http-proxy"), "{stderr}");
        assert!(!stderr.contains("private-canary"), "{stderr}");
    }
    for upstream in ["http://127.0.0.1:1", "HTTP://127.0.0.1:1"] {
        let local_launch = Command::new(bin())
            .args([
                "--launch-stdio",
                "--upstream",
                upstream,
                "--insecure-upstream",
                "--http-proxy",
                "http://127.0.0.1:2",
            ])
            .output()
            .unwrap();
        assert_eq!(local_launch.status.code(), Some(5));
        assert!(
            String::from_utf8_lossy(&local_launch.stderr)
                .contains("requires direct numeric loopback")
        );
    }
}

#[test]
fn outbound_proxy_https_gateway_handshake_honors_connect_timeout() {
    for trickle in [false, true] {
        let gateway = TcpListener::bind("127.0.0.1:0").unwrap();
        let gateway_url = format!("https://{}", gateway.local_addr().unwrap());
        let proxy = ProxyProcess::start(
            "https://p42-origin.invalid",
            &[
                "--http-proxy",
                &gateway_url,
                "--connect-timeout-secs",
                "1",
                "--upstream-timeout-secs",
                "6",
            ],
        );
        let (stop, stop_rx) = std::sync::mpsc::channel();
        let gateway = thread::spawn(move || {
            gateway.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + Duration::from_secs(4);
            let mut socket = loop {
                match gateway.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5));
                    }
                    result => panic!("TLS gateway was not contacted: {result:?}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut record_type = [0];
            socket.read_exact(&mut record_type).unwrap();
            assert_eq!(
                record_type,
                [22],
                "the gateway must receive a TLS handshake"
            );
            if trickle {
                // An incomplete loopback handshake record forces multiple socket reads.
                socket.write_all(&[22, 3, 3, 4, 0]).unwrap();
                for _ in 0..15 {
                    if !matches!(
                        stop_rx.recv_timeout(Duration::from_millis(200)),
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                    ) || socket.write_all(&[0]).is_err()
                    {
                        break;
                    }
                }
            } else {
                let _ = stop_rx.recv_timeout(Duration::from_secs(3));
            }
        });
        let client: ureq::Agent = ureq::Agent::config_builder()
            .proxy(None)
            .http_status_as_error(false)
            .build()
            .into();
        let started = Instant::now();
        let response = client.get(proxy.url("/v1/models")).call().unwrap();
        let elapsed = started.elapsed();
        let _ = stop.send(());
        gateway.join().unwrap();
        assert_eq!(response.status(), 504, "trickle={trickle}");
        assert!(
            elapsed < Duration::from_millis(2500),
            "trickle={trickle}: {elapsed:?}"
        );
    }
}

#[test]
fn upstream_tls_rejects_bad_ca_bundle_without_echoing_path_or_data() {
    let bundle = unique_temp_path("private_ca_bundle");
    for content in [
        None,
        Some(""),
        Some("-----BEGIN CERTIFICATE-----\nprivate-ca-data\n-----END CERTIFICATE-----\n"),
        Some("-----BEGIN CERTIFICATE-----\nMAMCAQE=\n-----END CERTIFICATE-----\n"),
    ] {
        if let Some(content) = content {
            std::fs::write(&bundle, content).unwrap();
        }
        let output = Command::new(bin())
            .args([
                "--upstream",
                "https://example.invalid",
                "--bind",
                "127.0.0.1:0",
                "--ca-bundle",
            ])
            .arg(&bundle)
            .env_remove("TOKENFOLD_CONFIG")
            .env_remove("TOKENFOLD_PROXY_CONFIG")
            .output()
            .unwrap();
        let error = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(5), "{error}");
        assert!(error.contains("--ca-bundle"), "{error}");
        for private in [
            "private_ca_bundle",
            "private-ca-data",
            "MAMCAQE",
            "listening",
        ] {
            assert!(!error.contains(private), "{error}");
        }
    }
    std::fs::remove_file(bundle).unwrap();
}

#[test]
fn trusted_routes_choose_longest_literal_segment_without_rewriting_the_target() {
    let default = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let broad = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let specific = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let broad_route = format!("/gateway=http://{}/broad", broad.server_addr());
    let specific_route = format!(
        "/gateway/chat/=http://{}/private-base/,name=private-route",
        specific.server_addr()
    );
    let proxy = ProxyProcess::start(
        &format!("http://{}/default", default.server_addr()),
        &[
            "--workers",
            "1",
            "--route",
            &broad_route,
            "--route",
            &specific_route,
            "--upstream-timeout-secs",
            "2",
            "--no-env-proxy",
        ],
    );
    let serve = |server: tiny_http::Server, paths: &'static [&str], status| {
        thread::spawn(move || {
            for path in paths {
                let req = server
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap()
                    .expect("expected request on the configured origin");
                assert_eq!(req.url(), *path);
                assert!(
                    !req.headers()
                        .iter()
                        .any(|h| h.field.equiv("X-TokenFold-Upstream"))
                );
                req.respond(Response::from_string(*path).with_status_code(StatusCode(status)))
                    .unwrap();
            }
        })
    };
    let default_worker = serve(
        default,
        &[
            "/default/gatewayish",
            "/default/gateway%2Fchat",
            "/default/elsewhere?q=/gateway/chat",
        ],
        200,
    );
    let broad_worker = serve(broad, &["/broad/gateway", "/broad/gateway/chatty"], 200);
    let specific_worker = serve(
        specific,
        &[
            "/private-base/gateway/chat/models?q=a%2Fb",
            "/private-base/elsewhere?q=/gateway/chat",
        ],
        429,
    );
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    for (path, expected_body, status, selector) in [
        (
            "/gateway/chat/models?q=a%2Fb",
            "/private-base/gateway/chat/models?q=a%2Fb",
            429,
            None,
        ),
        ("/gateway", "/broad/gateway", 200, None),
        ("/gateway/chatty", "/broad/gateway/chatty", 200, None),
        ("/gatewayish", "/default/gatewayish", 200, None),
        ("/gateway%2Fchat", "/default/gateway%2Fchat", 200, None),
        (
            "/elsewhere?q=/gateway/chat",
            "/default/elsewhere?q=/gateway/chat",
            200,
            None,
        ),
        (
            "/elsewhere?q=/gateway/chat",
            "/private-base/elsewhere?q=/gateway/chat",
            429,
            Some("private-route"),
        ),
        ("/livez", "ok", 200, Some("unknown-route")),
    ] {
        let mut request = client.get(proxy.url(path));
        if let Some(selector) = selector {
            request = request.header("X-TokenFold-Upstream", selector);
        }
        let response = request.call().unwrap();
        assert_eq!(response.status(), status);
        assert_eq!(body_text(response), expected_body);
    }
    default_worker.join().unwrap();
    broad_worker.join().unwrap();
    specific_worker.join().unwrap();
    let stderr = proxy.stderr_snapshot();
    for private in ["private-route", "private-base", "/gateway"] {
        assert!(!stderr.contains(private));
    }
}

#[test]
fn trusted_client_origins_are_exact_and_never_use_client_uri_for_forwarding() {
    let default = TcpListener::bind("127.0.0.1:0").unwrap();
    let denied = TcpListener::bind("127.0.0.1:0").unwrap();
    let selected = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let allowed = format!("http://{}", selected.server_addr());
    let unlisted = format!("http://{}", denied.local_addr().unwrap());
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{}", default.local_addr().unwrap()),
        &[
            "--allow-client-upstream",
            &allowed,
            "--no-env-proxy",
            "--observations",
        ],
        &[("TOKENFOLD_POLICY_DEADLINE_MS", "1000")],
    );
    let unlisted_path = format!("{allowed}/forbidden-mount");
    let unlisted_scheme = allowed.replacen("http://", "https://", 1);
    let credential_selector = allowed.replace("http://", "http://private-selector@");
    let ambiguous = format!("{allowed}, {unlisted}");
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .build()
        .into();
    for selector in [
        &unlisted,
        &unlisted_path,
        &unlisted_scheme,
        &credential_selector,
        &ambiguous,
    ] {
        let response = client
            .get(proxy.url("/v1/models"))
            .header("X-TokenFold-Upstream", selector)
            .call()
            .unwrap();
        assert_eq!(response.status(), 400, "{selector}");
        assert!(!body_text(response).contains(selector.as_str()));
    }
    let invalid = client
        .get(proxy.url("/v1/models"))
        .header("X-TokenFold-Upstream", &allowed)
        .header("X-TokenFold-Upstream", &allowed)
        .call()
        .unwrap();
    assert_eq!(invalid.status(), 400);
    assert!(!body_text(invalid).contains(&allowed));
    for listener in [&default, &denied] {
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
    assert!(
        selected
            .recv_timeout(Duration::from_millis(30))
            .unwrap()
            .is_none()
    );

    let fixtures: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/sdk-prepare/requests.json"
    ))
    .unwrap();
    let fixture = fixtures
        .iter()
        .find(|item| item["call"]["protocol"] == "anthropic_messages")
        .unwrap();
    let raw = fixture["call"]["request"].as_str().unwrap();
    let golden = fixture["expected"]["output"].as_str().unwrap().to_owned();
    let count_body = |body: &str| body.replace(r#""max_tokens":256,"#, "");
    let provider = thread::spawn(move || {
        for (path, expected) in [
            ("/v1/messages?beta=a%2Fb", golden.clone()),
            ("/v1/messages/count_tokens?beta=a%2Fb", count_body(&golden)),
        ] {
            let mut request = selected
                .recv_timeout(Duration::from_secs(4))
                .unwrap()
                .unwrap();
            assert_eq!(request.url(), path);
            assert!(
                !request
                    .headers()
                    .iter()
                    .any(|h| h.field.equiv("X-TokenFold-Upstream"))
            );
            let mut actual = String::new();
            request.as_reader().read_to_string(&mut actual).unwrap();
            assert_eq!(actual, expected);
            request.respond(Response::from_string("ok")).unwrap();
        }
    });
    for (path, request) in [
        ("/v1/messages?beta=a%2Fb", raw.to_owned()),
        ("/v1/messages/count_tokens?beta=a%2Fb", count_body(raw)),
    ] {
        let response = client
            .post(proxy.url(path))
            .header("X-TokenFold-Upstream", format!("{allowed}/"))
            .header("Content-Type", "application/json")
            .header("X-TokenFold-Session-Id", "routed-count-pair")
            .send(request.as_bytes())
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(body_text(response), "ok");
    }
    provider.join().unwrap();
}

#[test]
fn trusted_allowlist_keeps_default_loopback_direct_under_an_ambient_proxy() {
    let local = spawn_json_upstream(r#"{"egress":"direct"}"#, "application/json");
    let gateway = TcpListener::bind("127.0.0.1:0").unwrap();
    gateway.set_nonblocking(true).unwrap();
    let ambient = format!("http://{}", gateway.local_addr().unwrap());
    let alternate = TcpListener::bind("127.0.0.1:0").unwrap();
    alternate.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", alternate.local_addr().unwrap());
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{local}"),
        &[
            "--allow-client-upstream",
            &origin,
            "--upstream-timeout-secs",
            "3",
        ],
        &[("ALL_PROXY", &ambient), ("NO_PROXY", ""), ("no_proxy", "")],
    );
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .build()
        .into();
    let direct = client.get(proxy.url("/v1/models")).call().unwrap();
    assert_eq!(direct.status(), 200);
    assert_eq!(body_text(direct), r#"{"egress":"direct"}"#);
    assert_eq!(
        gateway.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    // A selected alternate still opts into ambient egress. It never reaches the origin directly.
    let observer = refuse_one_gateway_connect(gateway, alternate.local_addr().unwrap().to_string());
    let forwarded = client
        .get(proxy.url("/v1/models"))
        .header("X-TokenFold-Upstream", origin)
        .call()
        .unwrap();
    assert!(!forwarded.status().is_success());
    observer.join().unwrap();
    assert_eq!(
        alternate.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn steering_pins_prefix_and_arm_across_turns_restart_and_changed_settings() {
    let root = unique_temp_path("output-steering");
    let receipts = root.join("receipts");
    std::fs::create_dir_all(&receipts).unwrap();
    let (addr, sent) = spawn_echo_upstream_for(7);
    let base = format!("http://{addr}");
    let env = [("TOKENFOLD_DATA_DIR", root.to_str().unwrap())];
    let client: ureq::Agent = ureq::Agent::config_builder().proxy(None).build().into();
    let first = r#"{"model":"gpt-4o","messages":[{"role":"user","content":"first"}]}"#;
    let second = r#"{"model":"gpt-4o","messages":[{"role":"user","content":"first"},{"role":"assistant","content":"reply"},{"role":"user","content":"second"}]}"#;
    let send = |proxy: &ProxyProcess, session: &str, body: &str, expected: Option<&str>| {
        let mut req = client
            .post(proxy.url("/v1/chat/completions"))
            .header("Content-Type", "application/json");
        if !session.is_empty() {
            req = req.header("X-TokenFold-Session-Id", session);
        }
        let response = req.send(body.as_bytes()).unwrap();
        assert_eq!(
            response
                .headers()
                .get("x-tokenfold-output-steering")
                .map(|v| v.to_str().unwrap()),
            expected
        );
        let headers = response.headers().clone();
        assert_eq!(body_text(response), r#"{"echo":true}"#);
        if expected == Some("v1:2:treatment") {
            assert!(!headers.contains_key("x-tokenfold-skip-reason"));
            assert!(
                !headers
                    .get("x-tokenfold-status")
                    .is_some_and(|v| v == "passthrough")
            );
            let id = headers["x-tokenfold-receipt-id"].to_str().unwrap();
            let raw = wait_for_receipt(&receipts.join(format!("{id}.receipt.json")));
            let receipt: serde_json::Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(receipt["fidelity"], "lossy");
            assert_eq!(receipt["saved_tokens"], 0);
            assert_eq!(
                receipt["feature_digest"],
                headers["x-tokenfold-feature-digest"].to_str().unwrap()
            );
        } else {
            assert!(!headers.contains_key("x-tokenfold-receipt-id"));
        }
        String::from_utf8(sent.lock().unwrap().clone()).unwrap()
    };
    let session = "fixed-conversation";
    let disabled = ProxyProcess::start_with_env(&base, &[], &env);
    assert_eq!(send(&disabled, session, first, None), first);
    drop(disabled);
    assert!(!root.join("steering").exists());
    let proxy = ProxyProcess::start_with_env(
        &base,
        &[
            "--output-steering",
            "2",
            "--receipts-dir",
            receipts.to_str().unwrap(),
        ],
        &env,
    );
    assert_eq!(send(&proxy, "", first, None), first);
    let structured = r#"{"model":"gpt-4o","messages":[{"role":"user","content":"first"}],"response_format":{"type":"json_object"}}"#;
    assert_eq!(send(&proxy, "skip", structured, None), structured);
    assert_eq!(
        std::fs::metadata(root.join("steering/pins.v1"))
            .unwrap()
            .len(),
        0
    );
    let treatment = Some("v1:2:treatment");
    let one = send(&proxy, session, first, treatment);
    assert!(one.contains("Tokenfold style v1.2"));
    let two = send(&proxy, session, second, treatment);
    assert!(two.starts_with(one.strip_suffix("]}").unwrap()));
    let events = wait_for_events(&proxy, 4);
    assert_eq!(
        events[3].policy_revision.as_deref(),
        Some("output_steering:v1:2:treatment")
    );
    assert!(!proxy.stderr_snapshot().contains(session));
    drop(proxy);
    let proxy = ProxyProcess::start_with_env(
        &base,
        &[
            "--output-steering",
            "4",
            "--output-holdout",
            "1",
            "--receipts-dir",
            receipts.to_str().unwrap(),
        ],
        &env,
    );
    assert_eq!(send(&proxy, session, second, treatment), two);
    assert_eq!(send(&proxy, "other", first, Some("v1:4:control")), first);
    drop(proxy);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn trusted_upstream_selection_isolates_pins_without_changing_the_measurement_session_id() {
    use serde_json::Value;

    let root = unique_temp_path("selected-upstream-sessions");
    let snapshot = root.join("ledger.json");
    let (first, _) = spawn_echo_upstream_for(2);
    let (second, _) = spawn_echo_upstream();
    let same = format!("/one=http://{first},name=one");
    let other = format!("/two=http://{second},name=two");
    let proxy = ProxyProcess::start(
        &format!("http://{first}"),
        &[
            "--route",
            &same,
            "--route",
            &other,
            "--no-env-proxy",
            "--observation-ledger-path",
            snapshot.to_str().unwrap(),
        ],
    );
    let mut request = chat_with_one_tool_result();
    request["model"] = "gpt-4o".into();
    let results: Value =
        serde_json::from_str(request["messages"][2]["content"].as_str().unwrap()).unwrap();
    request["messages"][2]["content"] = serde_json::to_string_pretty(&results).unwrap().into();
    let wire = request.to_string();
    let client: ureq::Agent = ureq::Agent::config_builder().proxy(None).build().into();
    let session = "same-caller-session";
    for (selector, expected) in [(None, 1), (Some("one"), 1), (Some("two"), 2)] {
        let mut outgoing = client
            .post(proxy.url("/v1/chat/completions"))
            .header("Content-Type", "application/json")
            .header("X-TokenFold-Session-Id", session);
        if let Some(selector) = selector {
            outgoing = outgoing.header("X-TokenFold-Upstream", selector);
        }
        assert_eq!(
            body_text(outgoing.send(wire.as_bytes()).unwrap()),
            r#"{"echo":true}"#
        );
        let recorded = std::fs::read_to_string(&snapshot).unwrap();
        let doc: Value = serde_json::from_str(&recorded).unwrap();
        assert_eq!(doc["sessions"].as_object().unwrap().len(), expected);
        assert!(
            !recorded.contains(session)
                && !recorded.contains(&first)
                && !recorded.contains(&second)
        );
    }
    let events = wait_for_events(&proxy, 3);
    let expected = opaque_id(session);
    assert!(
        events
            .iter()
            .all(|event| event.session_id.as_deref() == Some(expected.as_str()))
    );
    drop(proxy);
    std::fs::remove_file(&snapshot).unwrap();
    std::fs::remove_file(snapshot.with_extension("ledger-lock")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn operator_route_headers_scope_pins_across_custom_credential_rotation() {
    let root = unique_temp_path("operator-route-credential-rotation");
    let snapshot = root.join("ledger.json");
    let (upstream, _) = spawn_echo_upstream_for(6);
    let mut request = chat_with_one_tool_result();
    request["model"] = "gpt-4o".into();
    let anchor = "call_0123456789abcdef012345";
    request["messages"][1]["tool_calls"][0]["id"] = anchor.into();
    request["messages"][2]["tool_call_id"] = anchor.into();
    let results: serde_json::Value =
        serde_json::from_str(request["messages"][2]["content"].as_str().unwrap()).unwrap();
    request["messages"][2]["content"] = serde_json::to_string_pretty(&results).unwrap().into();
    let wire = request.to_string();
    let client: ureq::Agent = ureq::Agent::config_builder().proxy(None).build().into();
    let session = "caller-session-over-rotation";
    let measured_session = opaque_id(session);

    for (credential, expected_pins) in [("fixture-old", 2), ("fixture-old", 2), ("fixture-new", 4)]
    {
        let proxy = ProxyProcess::start_with_env(
            &format!("http://{upstream}"),
            &[
                "--route-header",
                "Authorization=ENV:TF_FIXTURE_AUTH",
                "--route-header",
                "X-Custom-Tenant-Key=ENV:TF_FIXTURE_ROTATING_AUTH",
                "--no-env-proxy",
                "--observation-ledger-path",
                snapshot.to_str().unwrap(),
            ],
            &[
                ("TF_FIXTURE_AUTH", "Bearer fixed-fixture-principal"),
                ("TF_FIXTURE_ROTATING_AUTH", credential),
            ],
        );
        for explicit in [true, false] {
            let mut outgoing = client
                .post(proxy.url("/v1/chat/completions"))
                .header("Content-Type", "application/json");
            if explicit {
                outgoing = outgoing.header("X-TokenFold-Session-Id", session);
            }
            assert_eq!(
                body_text(outgoing.send(wire.as_bytes()).unwrap()),
                r#"{"echo":true}"#
            );
        }
        let recorded = std::fs::read_to_string(&snapshot).unwrap();
        let doc: serde_json::Value = serde_json::from_str(&recorded).unwrap();
        assert_eq!(doc["sessions"].as_object().unwrap().len(), expected_pins);
        assert!(
            !recorded.contains(session)
                && !recorded.contains("fixture-old")
                && !recorded.contains("fixture-new")
        );
        assert_eq!(
            wait_for_events(&proxy, 2)[0].session_id.as_deref(),
            Some(measured_session.as_str())
        );
    }
    std::fs::remove_file(&snapshot).unwrap();
    std::fs::remove_file(snapshot.with_extension("ledger-lock")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn operator_route_headers_replace_client_copies_without_crossing_routes_or_retries() {
    let default = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let named = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let default_base = format!("http://{}", default.server_addr());
    let named_base = format!("http://{}", named.server_addr());
    let named_route = format!("/special={named_base},name=lane");
    let proxy = ProxyProcess::start_with_env(
        &default_base,
        &[
            "--route",
            &named_route,
            "--allow-client-upstream",
            &named_base,
            "--no-env-proxy",
            "--route-header",
            "Authorization=ENV:TF_FIXTURE_DEFAULT_AUTH",
            "--route-header",
            "lane:X-Api-Key=ENV:TF_FIXTURE_LANE_AUTH",
            "--retry-max-attempts",
            "1",
            "--upstream-timeout-secs",
            "3",
        ],
        &[
            ("TF_FIXTURE_DEFAULT_AUTH", "Bearer fixture-default-auth"),
            ("TF_FIXTURE_LANE_AUTH", "fixture-lane-auth"),
        ],
    );
    let client: ureq::Agent = ureq::Agent::config_builder().proxy(None).build().into();
    assert_eq!(
        client.get(proxy.url("/readyz")).call().unwrap().status(),
        200
    );
    assert!(
        default
            .recv_timeout(Duration::from_millis(25))
            .unwrap()
            .is_none()
    );
    assert!(
        named
            .recv_timeout(Duration::from_millis(25))
            .unwrap()
            .is_none()
    );

    let first = thread::spawn(move || {
        for status in [429, 200] {
            let request = default
                .recv_timeout(Duration::from_secs(4))
                .unwrap()
                .unwrap();
            assert_eq!(request.url(), "/v1/models");
            let auth = request
                .headers()
                .iter()
                .filter(|h| h.field.equiv("Authorization"))
                .map(|h| h.value.as_str())
                .collect::<Vec<_>>();
            assert_eq!(auth, ["Bearer fixture-default-auth"]);
            assert!(!request.headers().iter().any(|h| h.field.equiv("X-Api-Key")));
            request
                .respond(
                    Response::from_string("default")
                        .with_status_code(StatusCode(status))
                        .with_header(Header::from_bytes("Retry-After", "0").unwrap()),
                )
                .unwrap();
        }
    });
    let second =
        thread::spawn(move || {
            for (path, expected) in [
                ("/v1/models", Some("fixture-lane-auth")),
                ("/special/v1/models", Some("fixture-lane-auth")),
                ("/v1/models", None),
            ] {
                let request = named.recv_timeout(Duration::from_secs(4)).unwrap().unwrap();
                assert_eq!(request.url(), path);
                let keys = request
                    .headers()
                    .iter()
                    .filter(|h| h.field.equiv("X-Api-Key"))
                    .map(|h| h.value.as_str())
                    .collect::<Vec<_>>();
                assert_eq!(keys, expected.into_iter().collect::<Vec<_>>());
                assert!(!request.headers().iter().any(
                    |h| h.field.equiv("Authorization") || h.field.equiv("X-TokenFold-Upstream")
                ));
                request.respond(Response::from_string("named")).unwrap();
            }
        });

    let response = client
        .get(proxy.url("/v1/models"))
        .header("Authorization", "Basic caller-one")
        .header("authorization", "Bearer caller-two")
        .call()
        .unwrap();
    assert_eq!(body_text(response), "default");
    let response = client
        .get(proxy.url("/v1/models"))
        .header("X-TokenFold-Upstream", "lane")
        .header("X-Api-Key", "caller-one")
        .header("x-api-key", "caller-two")
        .call()
        .unwrap();
    assert_eq!(body_text(response), "named");
    assert_eq!(
        body_text(client.get(proxy.url("/special/v1/models")).call().unwrap()),
        "named"
    );
    let response = client
        .get(proxy.url("/v1/models"))
        .header("X-TokenFold-Upstream", named_base)
        .call()
        .unwrap();
    assert_eq!(body_text(response), "named");
    first.join().unwrap();
    second.join().unwrap();
    let log = proxy.stderr_snapshot();
    assert!(
        !log.contains("fixture-default-auth") && !log.contains("fixture-lane-auth"),
        "{log}"
    );
    let events = wait_for_events(&proxy, 5);
    use tokenfold_core::measurement::AuthKind::{ApiKey, Bearer, None as NoAuth};
    assert_eq!(
        events
            .iter()
            .map(|event| event.auth_kind.unwrap())
            .collect::<Vec<_>>(),
        [Bearer, Bearer, ApiKey, ApiKey, NoAuth]
    );
}

#[test]
fn operator_route_headers_reject_unsafe_or_missing_settings_without_echoing_values() {
    for args in [
        &["--route-header", "Authorization=ENV:TF_FIXTURE_MISSING"][..],
        &["--route-header", "Authorization=ENV:TF_FIXTURE_BAD_AUTH"][..],
        &["--route-header", "Host=ENV:TF_FIXTURE_AUTH"][..],
        &["--route-header", "HTTP2-Settings=ENV:TF_FIXTURE_AUTH"][..],
        &["--route-header", "X-TokenFold-Upstream=ENV:TF_FIXTURE_AUTH"][..],
        &["--route-header", "Content-Encoding=ENV:TF_FIXTURE_AUTH"][..],
        &[
            "--route-header",
            "private-route:Authorization=ENV:TF_FIXTURE_AUTH",
        ][..],
        &[
            "--route-header",
            "Authorization=ENV:TF_FIXTURE_AUTH",
            "--route-header",
            "authorization=ENV:TF_FIXTURE_AUTH",
        ][..],
    ] {
        let output = Command::new(bin())
            .args(["--upstream", "https://example.invalid"])
            .args(args)
            .env_remove("TF_FIXTURE_MISSING")
            .env("TF_FIXTURE_BAD_AUTH", "secret-canary\r\nnot-a-header")
            .env("TF_FIXTURE_AUTH", "secret-canary")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(5), "{stderr}");
        assert!(stderr.contains("--route-header"), "{stderr}");
        assert!(
            !stderr.contains("secret-canary")
                && !stderr.contains("private-route")
                && !stderr.contains("TF_FIXTURE"),
            "{stderr}"
        );
    }
}

#[test]
fn trusted_routes_from_host_config_keep_control_endpoints_local() {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let addr = upstream.server_addr();
    let path = unique_temp_path("host_routes").with_extension("toml");
    std::fs::write(&path, format!("[proxy]\nroutes = [\"/=http://{addr}\"]\n")).unwrap();
    let proxy = ProxyProcess::start(
        "http://127.0.0.1:1",
        &["--config", path.to_str().unwrap(), "--workers", "1"],
    );
    let ready: serde_json::Value =
        serde_json::from_str(&body_text(ureq::get(proxy.url("/readyz")).call().unwrap())).unwrap();
    assert_eq!(ready["ready"], true);
    let response = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .send(br#"{"content":"local"}"#.as_slice())
        .unwrap();
    assert_eq!(response.status(), 200);
    let provider = thread::spawn(move || {
        let req = upstream
            .recv_timeout(Duration::from_secs(3))
            .unwrap()
            .unwrap();
        assert_eq!(req.url(), "/v1/models");
        assert!(
            !req.headers()
                .iter()
                .any(|h| h.field.equiv("X-TokenFold-Upstream"))
        );
        req.respond(Response::from_string("provider")).unwrap();
    });
    assert_eq!(
        body_text(
            ureq::get(proxy.url("/v1/models"))
                .header("X-TokenFold-Upstream", "https://unused.invalid")
                .call()
                .unwrap()
        ),
        "provider"
    );
    provider.join().unwrap();
    drop(proxy);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn trusted_routes_reject_invalid_settings_without_label_or_destination_disclosure() {
    for (routes, allow_http) in [
        (
            &[
                "/x=https://private-route.invalid",
                "/x/=https://example.invalid",
            ][..],
            false,
        ),
        (
            &[
                "/x=https://private-route.invalid,name=private-route",
                "/y=https://example.invalid,name=private-route",
            ][..],
            false,
        ),
        (&["/x?private-route=https://example.invalid"][..], false),
        (
            &["/health/private-route=https://example.invalid"][..],
            false,
        ),
        (&["/x/../private-route=https://example.invalid"][..], false),
        (&["/x=https://private-route@example.invalid"][..], false),
        (&["/x=http://private-route.invalid"][..], false),
        (
            &["/x=https://example.invalid,provider=private-route"][..],
            false,
        ),
        (
            &["/x=https://example.invalid,provider=ollama,provider=vllm"][..],
            false,
        ),
        (&["/x=ftp://private-route.invalid"][..], true),
        (
            &["/x=https://example.invalid,name=private-route/invalid"][..],
            false,
        ),
    ] {
        let mut command = Command::new(bin());
        command
            .args([
                "--upstream",
                "https://example.invalid",
                "--bind",
                "127.0.0.1:0",
            ])
            .env_remove("TOKENFOLD_PROXY_INSECURE_UPSTREAM")
            .env_remove("TOKENFOLD_CONFIG")
            .env_remove("TOKENFOLD_PROXY_CONFIG");
        if allow_http {
            command.arg("--insecure-upstream");
        }
        for route in routes {
            command.args(["--route", route]);
        }
        let output = command.output().unwrap();
        let error = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(5), "{error}");
        assert!(error.contains("--route"), "{error}");
        assert!(!error.contains("private-route"), "{error}");
    }
}

#[test]
fn proxy_config_table_env_and_flags_apply_in_precedence_order() {
    let path = unique_temp_path("host_proxy_settings").with_extension("toml");
    std::fs::write(&path, "[proxy]\nupstream = \"http://127.0.0.1:1\"\ninsecure_upstream = true\nbind = \"127.0.0.1:0\"\nworkers = 1\npreset = \"conservative\"\nmax_body_bytes = 120\n").unwrap();
    let mut command = Command::new(bin());
    command
        .arg("--config")
        .arg(&path)
        .args(["--preset", "balanced"])
        .env_remove("TOKENFOLD_PROXY_TOKEN")
        .env_remove("TOKENFOLD_DATA_DIR")
        .env_remove("TOKENFOLD_PROXY_IDLE_EXIT_SECS")
        .env("TOKENFOLD_ANALYTICS_ENABLED", "false")
        .env("XDG_DATA_HOME", unique_temp_path("proxy_config_data"))
        .env("TOKENFOLD_PROXY_PRESET", "aggressive")
        .env("TOKENFOLD_PROXY_MAX_BODY_BYTES", "48");
    let proxy = ProxyProcess::spawn_configured(command);
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let small = client
        .post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .send(br#"{"content":"small"}"#.as_slice())
        .unwrap();
    assert_eq!(small.status(), 200);
    let result: serde_json::Value = serde_json::from_str(&body_text(small)).unwrap();
    assert_eq!(result["report"]["preset"], "balanced");
    let large = client
        .post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .send(
            serde_json::json!({"content":"longer payload ".repeat(4)})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    assert_eq!(large.status(), 413);
    drop(proxy);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn proxy_config_refuses_invalid_inherited_settings_without_echoing_values() {
    let path = unique_temp_path("proxy_config_unknown_key").with_extension("toml");
    std::fs::write(
        &path,
        "[proxy]\nunknown_key = \"unpublished-option-value\"\n",
    )
    .unwrap();
    let from_file = Command::new(bin())
        .arg("--config")
        .arg(&path)
        .args(["--upstream", "not-a-url"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&from_file.stderr);
    assert_eq!(from_file.status.code(), Some(5), "{stderr}");
    assert!(stderr.contains("unknown setting in [proxy]"), "{stderr}");
    assert!(!stderr.contains("unpublished-option-value"), "{stderr}");

    std::fs::write(&path, "").unwrap();
    let from_env = Command::new(bin())
        .arg("--config")
        .arg(&path)
        .args(["--upstream", "not-a-url"])
        .env("TOKENFOLD_PROXY_WORKERS", "unpublished-option-value")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&from_env.stderr);
    assert_eq!(from_env.status.code(), Some(5), "{stderr}");
    assert!(stderr.contains("invalid proxy option from"), "{stderr}");
    assert!(!stderr.contains("unpublished-option-value"), "{stderr}");
    std::fs::write(
        &path,
        "[analytics]\nretention_days = \"unpublished-option-value\"\n",
    )
    .unwrap();
    let analytics = Command::new(bin())
        .args(["--upstream", "http://127.0.0.1:1", "--insecure-upstream"])
        .env("TOKENFOLD_PROXY_CONFIG", &path)
        .env_remove("TOKENFOLD_CONFIG")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&analytics.stderr);
    assert_eq!(analytics.status.code(), Some(5), "{stderr}");
    assert!(
        stderr.contains("invalid trusted [analytics] settings"),
        "{stderr}"
    );
    assert!(!stderr.contains("unpublished-option-value"), "{stderr}");
    std::fs::write(&path, "[retrieval]\nstore_path = 0\n").unwrap();
    let path_type = Command::new(bin())
        .arg("--config")
        .arg(&path)
        .args(["--upstream", "not-a-url"])
        .env_remove("TOKENFOLD_PROXY_RETRIEVAL_STORE_PATH")
        .env_remove("TOKENFOLD_RETRIEVAL_STORE_PATH")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&path_type.stderr);
    assert_eq!(path_type.status.code(), Some(5), "{stderr}");
    assert!(
        stderr.contains("invalid [retrieval].store_path setting"),
        "{stderr}"
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn proxy_enforces_host_and_browser_origin_on_control_routes() {
    let proxy = ProxyProcess::start("https://example.invalid", &[]);
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let assert_error = |response: ureq::http::Response<ureq::Body>, status| {
        assert_eq!(response.status(), status);
        assert_eq!(response.headers()["content-type"], "application/json");
        let body: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
        assert_eq!(body.as_object().unwrap().len(), 1);
        assert!(
            body["error"]
                .as_str()
                .is_some_and(|message| !message.is_empty())
        );
    };
    for path in [
        "/livez",
        "/dashboard",
        "/dashboard/style.css",
        "/config",
        "/stats",
        "/v1/compress",
        "/v1/retrieve/item",
        "/v1/models",
    ] {
        let response = client
            .get(proxy.url(path))
            .header("Host", "unlisted.invalid")
            .call()
            .unwrap();
        assert_error(response, 421);
    }
    for path in [
        "/stats",
        "/stats-history",
        "/dashboard",
        "/dashboard/style.css",
        "/config",
        "/admin/unknown",
    ] {
        let response = client
            .get(proxy.url(path))
            .header("Origin", "http://unlisted.invalid")
            .call()
            .unwrap();
        assert_error(response, 403);
    }
    for path in ["/stats", "/dashboard", "/dashboard/style.css", "/config"] {
        let response = client
            .get(proxy.url(path))
            .header("Sec-Fetch-Site", "cross-site")
            .call()
            .unwrap();
        assert_error(response, 403);
    }
    let response = client
        .get(proxy.url("/stats"))
        .header("Origin", format!("http://{}", proxy.addr))
        .call()
        .unwrap();
    assert_eq!(response.status(), 200);
    let response = client.get(proxy.url("/admin/unknown")).call().unwrap();
    assert_error(response, 404);

    let refusal = raw_request(
        &proxy.addr,
        "POST /v1/compress HTTP/1.1\r\nHost: unlisted.invalid\r\nExpect: 100-continue\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    );
    assert!(refusal.starts_with("HTTP/1.1 421"), "{refusal}");
}

#[test]
fn mcp_http_requires_opt_in_local_auth_and_single_json_rpc_messages() {
    const PING: &str = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    const TOKEN: &str = "private-mcp-proxy-token";
    const AUTH: &str = "X-TokenFold-Proxy-Token";
    const BOTH: &str = "application/json, text/event-stream";
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", upstream.server_addr());
    let env = [("TOKENFOLD_PROXY_TOKEN", TOKEN)];
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    let post = |proxy: &ProxyProcess, token: Option<&str>, accept: &str, media: &str| {
        let mut request = client
            .post(proxy.url("/mcp"))
            .header("Content-Type", media)
            .header("Accept", accept);
        if let Some(value) = token {
            request = request.header(AUTH, value);
        }
        request
    };
    let json = "application/json";
    let disabled = ProxyProcess::start_with_env(&base, &[], &env);
    assert_eq!(
        post(&disabled, Some(TOKEN), BOTH, json)
            .send(PING)
            .unwrap()
            .status(),
        404
    );
    drop(disabled);
    let proxy = ProxyProcess::start_with_env(&base, &["--mcp-http"], &env);
    let request = || post(&proxy, Some(TOKEN), BOTH, json);
    for token in [None, Some("not-authorized")] {
        assert_eq!(
            post(&proxy, token, BOTH, json).send(PING).unwrap().status(),
            401
        );
    }
    for (header, value, status) in [
        ("Host", "unlisted.invalid", 421),
        ("Origin", "http://unlisted.invalid", 403),
        ("Sec-Fetch-Site", "cross-site", 403),
        ("MCP-Protocol-Version", "invalid", 400),
    ] {
        assert_eq!(
            request().header(header, value).send(PING).unwrap().status(),
            status,
            "{header}"
        );
    }
    for (accept, media, status) in [
        (json, json, 406),
        ("text/event-stream", json, 406),
        ("application/json, text/event-stream;q=0", json, 406),
        (BOTH, "text/plain", 415),
    ] {
        assert_eq!(
            post(&proxy, Some(TOKEN), accept, media)
                .send(PING)
                .unwrap()
                .status(),
            status
        );
    }
    for body in [
        "{",
        "[]",
        r#"{"jsonrpc":"2.0","id":1,"method":"ping","method":"tools/list"}"#,
    ] {
        assert_eq!(request().send(body).unwrap().status(), 400);
    }
    let get = client
        .get(proxy.url("/mcp"))
        .header(AUTH, TOKEN)
        .header("Accept", "text/event-stream")
        .call()
        .unwrap();
    assert_eq!(get.status(), 405);
    let notification = request()
        .send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
        .unwrap();
    assert_eq!(notification.status(), 202);
    assert!(body_text(notification).is_empty());
    let reply = request()
        .header("Origin", proxy.url(""))
        .header("MCP-Protocol-Version", "2025-11-25")
        .send(PING)
        .unwrap();
    assert_eq!(reply.status(), 200);
    assert!(!reply.headers().contains_key("mcp-session-id"));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body_text(reply)).unwrap(),
        serde_json::json!({"jsonrpc":"2.0","id":1,"result":{}})
    );
    assert!(upstream.try_recv().unwrap().is_none());
    assert!(!proxy.stderr_snapshot().contains(TOKEN));
}

#[test]
fn mcp_http_shares_proxy_memory_without_exposing_stdio_workspace_reads() {
    use serde_json::{Value, json};
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let root = unique_temp_path("mcp_read");
    std::fs::create_dir(&root).unwrap();
    let original = r#"{"rows":[1,2,3],"note":"private-mcp-memory-fixture"}"#;
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    std::fs::write(root.join("private.txt"), original).unwrap();
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{}", upstream.server_addr()),
        &["--mcp-http", "--retrieval-backend", "memory"],
        &[
            ("TOKENFOLD_PROXY_TOKEN", "unit-test-token"),
            ("TOKENFOLD_MCP_READ", "1"),
            ("TOKENFOLD_MCP_READ_ROOTS", root.to_str().unwrap()),
            ("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "default"),
        ],
    );
    let rpc = |method: &str, params: Value| {
        let body = json!({"jsonrpc":"2.0","id":"call","method":method,"params":params});
        let reply = client
            .post(proxy.url("/mcp"))
            .header("X-TokenFold-Proxy-Token", "unit-test-token")
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .send(body.to_string().as_bytes())
            .unwrap();
        assert_eq!(reply.status(), 200);
        let value: Value = serde_json::from_str(&body_text(reply)).unwrap();
        assert_eq!(value["id"], "call");
        value
    };
    let list = rpc("tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    assert!(
        tools
            .iter()
            .any(|tool| tool["name"] == "tokenfold_retrieve")
    );
    assert!(!tools.iter().any(|tool| tool["name"] == "tokenfold_read"));
    let read = rpc(
        "tools/call",
        json!({"name":"tokenfold_read","arguments":{"path":"private.txt"}}),
    );
    assert_eq!(read["error"]["code"], -32602);
    assert!(!read.to_string().contains(original));
    let stored = client
        .post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Store-Originals", "true")
        .send(json!({"content":original}).to_string().as_bytes())
        .unwrap();
    assert_eq!(stored.status(), 200);
    let hash = tokenfold_core::retrieval_store::hex_sha256(original.as_bytes());
    let restore = |namespace: &str| {
        rpc(
            "tools/call",
            json!({"name":"tokenfold_retrieve","arguments":{"hash":hash,"namespace":namespace}}),
        )
    };
    let denied = restore("other");
    assert_eq!(
        denied["result"]["structuredContent"]["status"],
        "unauthorized"
    );
    assert!(!denied.to_string().contains(original));
    assert_eq!(
        restore("default")["result"]["structuredContent"]["content"],
        original
    );
    assert!(upstream.try_recv().unwrap().is_none());
    assert!(
        !proxy
            .stderr_snapshot()
            .contains("private-mcp-memory-fixture")
    );
    std::fs::remove_file(root.join("private.txt")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn dashboard_and_config_are_private_read_only_and_self_contained() {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{}/private-prefix", upstream.server_addr()),
        &[
            "--workers",
            "2",
            "--preset",
            "balanced",
            "--observe",
            "--no-env-proxy",
            "--route-header",
            "Authorization=ENV:TF_FIXTURE_AUTH",
        ],
        &[
            ("TF_FIXTURE_AUTH", "Bearer private-credential"),
            ("TOKENFOLD_PROXY_TOKEN", "private-proxy-token"),
        ],
    );
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    for (path, mime) in [
        ("/dashboard", "text/html"),
        ("/dashboard/style.css", "text/css"),
        ("/config", "application/json"),
    ] {
        let response = client
            .get(proxy.url(path))
            .header("Origin", format!("http://{}", proxy.addr))
            .call()
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert!(
            response.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with(mime)
        );
        if path == "/dashboard" {
            let policy = response.headers()["content-security-policy"]
                .to_str()
                .unwrap();
            assert!(
                policy.contains("default-src 'none'"),
                "unexpected CSP: {policy:?}"
            );
            assert!(policy.contains("style-src 'self'"));
            assert!(policy.split(';').any(|rule| rule.trim() == "img-src data:"));
        }
        let body = body_text(response);
        for forbidden in [
            "private-prefix",
            "private-credential",
            "private-proxy-token",
            "TF_FIXTURE_AUTH",
            "http://",
            "https://",
            "<script",
            "<form",
        ] {
            assert!(!body.contains(forbidden), "{path}: {forbidden}");
        }
        if path == "/dashboard" {
            assert!(body.contains("/dashboard/style.css"));
            assert!(body.contains(r#"rel="icon" href="data:,""#));
        } else if path == "/config" {
            let config: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(config["mode"], "observe");
            assert_eq!(config["preset"], "balanced");
            assert_eq!(config["workers"], 2);
        }
        assert_eq!(
            client.post(proxy.url(path)).send(b"{}").unwrap().status(),
            404
        );
        assert_eq!(
            client
                .get(proxy.url(&format!("{path}/unknown")))
                .call()
                .unwrap()
                .status(),
            404
        );
    }
    assert!(upstream.try_recv().unwrap().is_none());
}

impl Drop for ProxyProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // The slot's lock filename is permanent in real use; this isolated root
        // is private to a single killed test process and will not be reused.
        if let Some(record) = &self.scratch_registry {
            let _ = std::fs::remove_file(record);
            let _ = std::fs::remove_file(record.with_extension("lock"));
            let _ = std::fs::remove_file(record.with_extension("next"));
            let _ = std::fs::remove_dir(record.parent().unwrap());
        }
    }
}

/// Bare-metal HTTP request over a raw TCP socket, for framing edge cases the high-level `ureq`
/// client won't let us construct (duplicate/conflicting headers).
fn raw_request(addr: &str, raw: &str) -> String {
    // Windows intermittently drops these deliberately malformed sockets when several raw
    // clients close concurrently. The behavior under test is server framing, not client load.
    static RAW_REQUEST_LOCK: Mutex<()> = Mutex::new(());
    let _guard = RAW_REQUEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for attempt in 0..3 {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut response = String::new();
        // A reset after a partial read still yields the status line, so keep whatever arrived
        // instead of discarding it along with the error.
        let read_result = stream.read_to_string(&mut response);
        eprintln!(
            "raw_request addr={addr} attempt={} read={read_result:?} response_bytes={}",
            attempt + 1,
            response.len()
        );
        if !response.is_empty() {
            return response;
        }
        thread::sleep(Duration::from_millis(20));
    }
    String::new()
}

fn small_framed_response(reader: &mut impl BufRead, phase: &str) -> (String, String, Vec<u8>) {
    framed_response(reader, phase, 1024)
}

fn framed_response(
    reader: &mut impl BufRead,
    phase: &str,
    limit: usize,
) -> (String, String, Vec<u8>) {
    // Validate the HTTP frame without depending on raw TCP EOF delivery on Windows.
    let mut status = String::new();
    let count = reader
        .read_line(&mut status)
        .unwrap_or_else(|error| panic!("{phase}: status read failed: {error}"));
    assert!(count > 0, "{phase}: EOF before status");
    let mut headers = String::new();
    loop {
        let mut line = String::new();
        let count = reader
            .read_line(&mut line)
            .unwrap_or_else(|error| panic!("{phase}: header read failed: {error}"));
        assert!(count > 0, "{phase}: EOF before complete headers");
        if line == "\r\n" {
            break;
        }
        headers.push_str(&line);
    }
    let length = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length").then(|| {
                value
                    .trim()
                    .parse::<usize>()
                    .unwrap_or_else(|_| panic!("{phase}: invalid response body length"))
            })
        })
        .unwrap_or_else(|| panic!("{phase}: missing exact response body length"));
    assert!(
        length <= limit,
        "{phase}: unexpected response length: {length}"
    );
    let mut body = vec![0; length];
    reader
        .read_exact(&mut body)
        .unwrap_or_else(|error| panic!("{phase}: body read failed: {error}"));
    (status, headers, body)
}

fn complete_refusal(client: TcpStream, code: u16, phase: &str) -> Vec<u8> {
    let mut reader = BufReader::new(client);
    let (status, _, body) = small_framed_response(&mut reader, phase);
    assert!(
        status.starts_with(&format!("HTTP/1.1 {code} ")),
        "{phase}: {status:?}"
    );
    let trailing = reader
        .read(&mut [0])
        .unwrap_or_else(|error| panic!("{phase}: expected clean EOF: {error}"));
    assert_eq!(trailing, 0, "{phase}: trailing bytes after refusal");
    body
}

#[test]
fn websocket_relay_requires_verified_tls_and_preserves_early_bytes() {
    let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let bundle = unique_temp_path("ws_ca");
    std::fs::write(&bundle, cert.cert.pem()).unwrap();
    let tls = Arc::new(
        rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.cert.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der())
                    .into(),
            )
            .unwrap(),
    );
    for trusted in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut args = vec!["--stateless", "--websocket-relay", "--no-env-proxy"];
        if trusted {
            args.extend(["--ca-bundle", bundle.to_str().unwrap()]);
        }
        let proxy = ProxyProcess::start(
            &format!("https://{}", listener.local_addr().unwrap()),
            &args,
        );
        let mut client = TcpStream::connect(&proxy.addr).unwrap();
        let wait = Duration::from_secs(5);
        client.set_read_timeout(Some(wait)).unwrap();
        client.write_all(b"GET /v1/responses HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nX-TokenFold-Fixture: private\r\n\r\n\x89\x80abcd").unwrap();
        listener.set_nonblocking(true).unwrap();
        let start = Instant::now();
        let socket = loop {
            if let Ok((socket, _)) = listener.accept() {
                break socket;
            }
            assert!(start.elapsed() < wait, "no TLS connection");
            thread::sleep(Duration::from_millis(10));
        };
        socket.set_nonblocking(false).unwrap();
        socket.set_read_timeout(Some(wait)).unwrap();
        let mut origin = BufReader::new(rustls::StreamOwned::new(
            rustls::ServerConnection::new(tls.clone()).unwrap(),
            socket,
        ));
        let mut line = String::new();
        if trusted {
            loop {
                line.clear();
                assert!(origin.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                assert!(!line.to_ascii_lowercase().contains("x-tokenfold-"));
            }
            origin.get_mut().write_all(b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n").unwrap();
            origin.get_mut().flush().unwrap();
            let mut frame = [0; 6];
            origin.read_exact(&mut frame).unwrap();
            assert_eq!(&frame, b"\x89\x80abcd");
        } else {
            assert!(origin.read_line(&mut line).is_err() && line.is_empty());
        }
        line.clear();
        BufReader::new(client).read_line(&mut line).unwrap();
        assert!(
            line.starts_with(if trusted {
                "HTTP/1.1 101 "
            } else {
                "HTTP/1.1 502 "
            }),
            "{line}"
        );
    }
    std::fs::remove_file(bundle).unwrap();
}

#[test]
fn ordinary_websocket_offer_gets_the_complete_http_fallback_response() {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(
        &format!("http://{}", upstream.server_addr()),
        &["--stateless"],
    );
    let mut client = TcpStream::connect(&proxy.addr).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    client.write_all(b"GET /v1/responses HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n").unwrap();
    let (status, _, body) =
        small_framed_response(&mut BufReader::new(client), "HTTP fallback response");
    assert!(status.starts_with("HTTP/1.1 426 "), "{status}");
    assert_eq!(
        body,
        br#"{"error":"WebSocket relay is unavailable; use Responses HTTP streaming"}"#
    );
    assert!(upstream.try_recv().unwrap().is_none());
}

#[test]
fn responses_upgrade_signals_http_fallback_without_waiting_for_a_body() {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", upstream.server_addr());
    let mut proxy = ProxyProcess::start(&base, &["--stateless"]);
    let addr = &proxy.addr;
    let stderr = &proxy.stderr;

    let mut upgrade = |path: &str, host: &str, connection: &str, expected: &str| {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(stream, "GET {path} HTTP/1.1\r\nHost: {host}\r\n{connection}\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n").unwrap();
        // A real client waits for the response before sending any upgraded bytes.
        let mut response = String::new();
        let read = BufReader::new(stream).read_line(&mut response);
        if read.is_err() || !response.starts_with(expected) || !response.ends_with("\r\n") {
            // Give the background stderr reader a chance to capture the worker's access log.
            thread::sleep(Duration::from_millis(20));
            panic!(
                "upgrade {path:?} host={host:?} connection={connection:?} expected={expected:?}, read={read:?}, response={response:?}, child={:?}\nproxy stderr:\n{}",
                proxy.child.try_wait(),
                stderr.lock().unwrap(),
            );
        }
    };
    let combined = "Connection: keep-alive, Upgrade";
    upgrade("/v1/responses", "bad.invalid", combined, "HTTP/1.1 421");
    upgrade("/v1/responses#fragment", addr, combined, "HTTP/1.1 400");
    for path in [
        "/v1/responses",
        "/tenant/backend-api/codex/responses?fixture=1",
    ] {
        upgrade(path, addr, combined, "HTTP/1.1 426");
    }
    let split = "Connection: keep-alive\r\nConnection: Upgrade";
    upgrade("/v1/responses", addr, split, "HTTP/1.1 426");
    for path in ["/v1/other", "/admin/v1/responses"] {
        upgrade(path, addr, combined, "HTTP/1.1 501");
    }
    assert!(
        upstream.try_recv().unwrap().is_none(),
        "an upgrade reached the upstream"
    );

    let provider = thread::spawn(move || {
        let request = upstream
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(request.method(), &tiny_http::Method::Post);
        assert_eq!(request.url(), "/v1/responses");
        request
            .respond(Response::from_string("upstream HTTP result"))
            .unwrap();
    });
    let response = ureq::post(proxy.url("/v1/responses"))
        .send(b"{}".as_slice())
        .unwrap();
    assert_eq!(body_text(response), "upstream HTTP result");
    provider.join().unwrap();
}

// ---- startup validation ----

#[test]
fn owned_codex_proxy_requires_the_launch_bearer_for_upstream_requests() {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", upstream.server_addr());
    let provider = thread::spawn(move || {
        let request = upstream
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        let _ = request.respond(Response::from_string("provider reached"));
    });
    let mut command = Command::new(bin());
    command
        .args([
            "--launch-stdio",
            "--stateless",
            "--bind",
            "127.0.0.1:0",
            "--upstream",
            &base,
            "--insecure-upstream",
            "--no-env-proxy",
        ])
        .env("TOKENFOLD_LAUNCH_CODEX_API", "1")
        .env("CODEX_API_KEY", "fixture-launch-api-key")
        .env_remove("TOKENFOLD_PROXY_TOKEN")
        .env_remove("TOKENFOLD_CONFIG")
        .stdin(Stdio::piped());
    let proxy = ProxyProcess::spawn_configured(command);
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    fn request_failed(case: &str, error: ureq::Error) -> ! {
        match error {
            ureq::Error::Timeout(phase) => panic!("{case}: proxy response timed out in {phase:?}"),
            ureq::Error::Io(error) => {
                panic!(
                    "{case}: loopback I/O {:?} ({:?})",
                    error.kind(),
                    error.raw_os_error()
                )
            }
            _ => panic!("{case}: loopback request failed"),
        }
    }

    const AUTH: (&str, &str) = ("Authorization", "Bearer fixture-launch-api-key");
    for (case, headers) in [
        ("missing bearer", &[][..]),
        (
            "incorrect bearer",
            &[("Authorization", "Bearer unexpected-fixture-auth")][..],
        ),
        ("duplicate bearer", &[AUTH, AUTH][..]),
        (
            "alternate API key",
            &[AUTH, ("X-Api-Key", "another-fixture")][..],
        ),
        (
            "alternate cookie",
            &[AUTH, ("Cookie", "account=another-fixture")][..],
        ),
    ] {
        let mut request = client.post(proxy.url("/v1/responses"));
        for &(name, value) in headers {
            request = request.header(name, value);
        }
        let rejected = request
            .send(b"{}".as_slice())
            .unwrap_or_else(|error| request_failed(case, error));
        assert_eq!(rejected.status(), 401, "{case}");
    }
    let authorized = client
        .post(proxy.url("/v1/responses"))
        .header("Authorization", "Bearer fixture-launch-api-key")
        .send(b"{}".as_slice())
        .unwrap_or_else(|error| request_failed("authorized bearer", error));
    assert_eq!(authorized.status(), 200, "authorized bearer");
    assert!(
        body_text(authorized) == "provider reached",
        "authorized bearer did not reach the upstream fixture"
    );
    provider.join().unwrap();
}

#[test]
fn codex_chatgpt_rejects_other_origins_and_route_overrides_before_binding() {
    for (origin, extra) in [
        ("https://chatgpt.com.example.invalid", &[][..]),
        ("https://chatgpt.com", &["--websocket-relay"]),
        (
            "https://chatgpt.com",
            &["--route", "/tenant=https://example.invalid"],
        ),
        ("https://chatgpt.com", &["--no-compress"]),
        ("https://chatgpt.com", &["--observe"]),
    ] {
        let out = Command::new(bin())
            .args([
                "--launch-stdio",
                "--bind",
                "127.0.0.1:0",
                "--upstream",
                origin,
                "--upstream-provider",
                "codex-chatgpt",
                "--stateless",
                "--client-usage",
                "provider",
                "--no-env-proxy",
            ])
            .args(extra)
            .env_remove("TOKENFOLD_CONFIG")
            .output()
            .unwrap();
        assert!(
            !out.status.success() && out.stdout.is_empty(),
            "{extra:?}: {out:?}"
        );
        assert!(!String::from_utf8_lossy(&out.stderr).contains("example.invalid"));
    }
}

#[test]
fn codex_chatgpt_only_forwards_authenticated_backend_responses() {
    const PATH: &str = "/backend-api/codex/responses";
    const AUTH: (&str, &str) = ("Authorization", "Bearer fixture-chatgpt-access");
    const ACCOUNT: (&str, &str) = ("ChatGPT-Account-Id", "fixture-chatgpt-account");
    const BODY: &str = r#"{"model":"fixture","input":[{"role":"user","content":"hello"}],"store":false,"stream":true}"#;
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(
        &format!("http://{}", upstream.server_addr()),
        &[
            "--upstream-provider",
            "codex-chatgpt",
            "--stateless",
            "--no-env-proxy",
            "--client-usage",
            "provider",
        ],
    );
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    let post = |path: &str, headers: &[(&str, &str)], body: &str| {
        let mut req = client
            .post(proxy.url(path))
            .header("Content-Type", "application/json");
        for &(name, value) in headers {
            req = req.header(name, value);
        }
        req.send(body).unwrap()
    };
    for headers in [
        &[AUTH][..],
        &[ACCOUNT],
        &[AUTH, AUTH, ACCOUNT],
        &[AUTH, ACCOUNT, ACCOUNT],
        &[AUTH, ACCOUNT, ("Cookie", "session=fixture")],
    ] {
        assert_eq!(post(PATH, headers, BODY).status(), 401);
    }
    for path in ["/v1/responses", "/backend-api/codex/responses?other=1"] {
        assert_eq!(post(path, &[AUTH, ACCOUNT], BODY).status(), 404);
    }
    for extra in [("Content-Encoding", "gzip"), ("X-TokenFold-Bypass", "true")] {
        assert_eq!(post(PATH, &[AUTH, ACCOUNT, extra], BODY).status(), 400);
    }
    for body in ["{", "{}", r#"{"model":"fixture","input":[]}"#] {
        assert_eq!(post(PATH, &[AUTH, ACCOUNT], body).status(), 400);
    }
    assert!(upstream.try_recv().unwrap().is_none());

    let provider = thread::spawn(move || {
        let mut request = upstream
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(request.url(), PATH);
        assert_eq!(request.method(), &tiny_http::Method::Post);
        for (name, value) in [AUTH, ACCOUNT] {
            let values: Vec<_> = request
                .headers()
                .iter()
                .filter(|h| h.field.equiv(name))
                .map(|h| h.value.as_str())
                .collect();
            assert_eq!(values, [value]);
        }
        let actual: serde_json::Value = serde_json::from_reader(request.as_reader()).unwrap();
        assert_eq!(
            actual,
            serde_json::from_str::<serde_json::Value>(BODY).unwrap()
        );
        request
            .respond(Response::from_string("fixture-ok"))
            .unwrap();
    });
    let reply = post(PATH, &[AUTH, ACCOUNT], BODY);
    assert_eq!(reply.status(), 200);
    assert_eq!(body_text(reply), "fixture-ok");
    provider.join().unwrap();
    let logs = proxy.stderr_snapshot();
    assert!(!logs.contains("fixture-chatgpt-access") && !logs.contains(ACCOUNT.1));
}

#[test]
fn owned_copilot_proxy_only_forwards_byte_exact_byok_chat() {
    use tokenfold_core::proxy_registry::{LAUNCH_COPILOT_ENV, ProxyIdentity};

    const CHAT: &str = "/v1/chat/completions";
    const AUTH: &str = "Bearer fixture-copilot-key";
    const BODY: &str =
        r#"{ "model":"fixture", "messages":[{"role":"user","content":"hello\u0021"}] }"#;
    const SECRET: &str = r#"{"model":"fixture","messages":[{"role":"user","content":"sk-proj-synthetic_never_forward_test_value"}]}"#;
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let mut command = Command::new(bin());
    command
        .args([
            "--launch-stdio",
            "--stateless",
            "--no-compress",
            "--client-usage",
            "provider",
            "--bind",
            "127.0.0.1:0",
            "--upstream",
            &format!("http://{}", upstream.server_addr()),
            "--insecure-upstream",
            "--no-env-proxy",
        ])
        .env(LAUNCH_COPILOT_ENV, "1")
        .env("COPILOT_PROVIDER_API_KEY", "fixture-copilot-key")
        .env_remove("TOKENFOLD_PROXY_TOKEN")
        .env_remove("TOKENFOLD_CONFIG")
        .stdin(Stdio::piped());
    let proxy = ProxyProcess::spawn_configured(command);
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    let health = body_text(client.get(proxy.url("/health")).call().unwrap());
    let identity: ProxyIdentity = serde_json::from_str(&health).unwrap();
    assert!(identity.copilot_passthrough);
    assert!(!identity.codex_api_key_only && !identity.uncompressed_client_usage);
    assert!(!identity.registered && !identity.reusable);
    assert!(!health.contains("fixture-copilot-key"));

    let post = |path: &str, auth: &str| {
        client
            .post(proxy.url(path))
            .header("Authorization", auth)
            .header("Content-Type", "application/json")
    };
    for (path, auth, body, status) in [
        (CHAT, "Bearer wrong-key", BODY, 401),
        ("/v1/responses", AUTH, BODY, 404),
        ("/v1/chat/completions?other=1", AUTH, BODY, 404),
        (CHAT, AUTH, SECRET, 400),
        (CHAT, AUTH, "{", 400),
        (
            CHAT,
            AUTH,
            r#"{"model":"a","model":"b","messages":[{"role":"user","content":"hello"}]}"#,
            400,
        ),
    ] {
        assert_eq!(
            post(path, auth).send(body).unwrap().status(),
            status,
            "{path}"
        );
    }
    let mixed = post(CHAT, AUTH)
        .header("Cookie", "account=unrelated-fixture")
        .send(BODY)
        .unwrap();
    assert_eq!(mixed.status(), 401);
    let bypass = post(CHAT, AUTH)
        .header("X-TokenFold-Bypass", "true")
        .send(BODY)
        .unwrap();
    assert_eq!(bypass.status(), 400);
    assert!(upstream.try_recv().unwrap().is_none());

    let provider = thread::spawn(move || {
        let mut request = upstream
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(request.url(), CHAT);
        assert_eq!(request.method(), &tiny_http::Method::Post);
        assert!(
            request
                .headers()
                .iter()
                .any(|h| h.field.equiv("Authorization") && h.value.as_str() == AUTH)
        );
        let mut bytes = Vec::new();
        request.as_reader().read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, BODY.as_bytes());
        request
            .respond(Response::from_string("fixture-ok"))
            .unwrap();
    });
    let reply = post(CHAT, AUTH).send(BODY).unwrap();
    assert_eq!(reply.status(), 200);
    assert_eq!(body_text(reply), "fixture-ok");
    provider.join().unwrap();
    let logs = proxy.stderr_snapshot();
    assert!(!logs.contains("fixture-copilot-key") && !logs.contains("synthetic_never_forward"));
}

#[test]
fn owned_codex_proxy_refuses_operator_header_overrides() {
    let result = Command::new(bin())
        .args([
            "--launch-stdio",
            "--stateless",
            "--bind",
            "127.0.0.1:0",
            "--upstream",
            "http://127.0.0.1:9",
            "--insecure-upstream",
            "--no-env-proxy",
            "--route-header",
            "Authorization=ENV:FIXTURE_ROUTE_AUTH",
        ])
        .env("TOKENFOLD_LAUNCH_CODEX_API", "1")
        .env("CODEX_API_KEY", "fixture-launch-api-key")
        .env("FIXTURE_ROUTE_AUTH", "Bearer fixture-alternate-key")
        .env_remove("TOKENFOLD_CONFIG")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(5), "{result:?}");
    assert!(
        result.stdout.is_empty(),
        "the proxy reported readiness: {result:?}"
    );
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("route headers") && !stderr.contains("fixture-alternate-key"),
        "{stderr}"
    );
}

#[test]
fn local_openai_compatible_routes_are_direct_and_label_actual_provider_attempts() {
    const REQUEST: &str =
        r#"{"model":"fixture-model","messages":[{"role":"user","content":"say hello"}]}"#;
    const REPLY: &str = r#"{"choices":[{"message":{"role":"assistant","content":"hello"}}],"usage":{"prompt_tokens":8,"completion_tokens":2,"total_tokens":10}}"#;
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let gateway = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", upstream.server_addr());
    let egress = format!("http://{}", gateway.server_addr());
    let config = unique_temp_path("loopback_provider_config").with_extension("toml");
    std::fs::write(&config, "[proxy]\n").unwrap();
    let mut cmd = Command::new(bin());
    cmd.arg("--config")
        .arg(&config)
        .env_remove("TOKENFOLD_PROXY_INSECURE_UPSTREAM")
        .args([
            "--bind",
            "127.0.0.1:0",
            "--workers",
            "1",
            "--stateless",
            "--no-compress",
            "--upstream",
            &base,
            "--upstream-provider",
            "ollama",
            "--http-proxy",
            &egress,
            "--upstream-timeout-secs",
            "2",
            "--route",
            &format!("/edge={base},name=vllm,provider=vllm"),
            "--route",
            &format!("/llama={base},provider=llama.cpp,name=llama"),
            "--allow-client-upstream",
            &base,
        ]);
    let proxy = ProxyProcess::spawn_configured(cmd);
    let fixture = thread::spawn(move || {
        for path in [
            "/v1/chat/completions",
            "/edge/v1/chat/completions",
            "/v1/chat/completions",
            "/v1/chat/completions",
        ] {
            let mut req = upstream
                .recv_timeout(Duration::from_secs(4))
                .unwrap()
                .unwrap();
            assert_eq!(req.url(), path);
            assert!(
                !req.headers()
                    .iter()
                    .any(|h| h.field.equiv("X-TokenFold-Provider"))
            );
            let mut body = String::new();
            req.as_reader().read_to_string(&mut body).unwrap();
            assert_eq!(body, REQUEST);
            req.respond(
                Response::from_string(REPLY)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
            )
            .unwrap();
        }
    });
    let client: ureq::Agent = ureq::Agent::config_builder().proxy(None).build().into();
    for (path, selector) in [
        ("/v1/chat/completions", None),
        ("/edge/v1/chat/completions", None),
        ("/v1/chat/completions", Some("llama")),
        ("/v1/chat/completions", Some(base.as_str())),
    ] {
        let mut req = client
            .post(proxy.url(path))
            .header("Content-Type", "application/json")
            .header("X-TokenFold-Provider", "forged");
        if let Some(selector) = selector {
            req = req.header("X-TokenFold-Upstream", selector);
        }
        assert_eq!(body_text(req.send(REQUEST.as_bytes()).unwrap()), REPLY);
    }
    fixture.join().unwrap();
    assert!(
        gateway
            .recv_timeout(Duration::from_millis(25))
            .unwrap()
            .is_none()
    );
    let events = wait_for_events(&proxy, 4);
    assert_eq!(events.len(), 4, "{}", proxy.stderr_snapshot());
    for (event, expected) in
        events
            .iter()
            .zip([Some("ollama"), Some("vllm"), Some("llama.cpp"), None])
    {
        let json = serde_json::to_value(event).unwrap();
        assert_eq!(json["provider_label"].as_str(), expected);
        assert_eq!(event.provider_usage.unwrap().total(), Some(10));
    }
    drop(proxy);
    std::fs::remove_file(config).unwrap();
}

#[test]
fn startup_rejects_unknown_default_provider_without_echoing_the_label() {
    let output = Command::new(bin())
        .args([
            "--upstream",
            "https://example.invalid",
            "--upstream-provider",
            "private-label-canary",
        ])
        .output()
        .unwrap();
    let error = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(2), "{error}");
    assert!(error.contains("--upstream-provider"));
    assert!(!error.contains("private-label-canary"));
}

#[test]
fn refuses_http_upstream_without_insecure_flag() {
    let addr = free_addr();
    let status = Command::new(bin())
        .args(["--upstream", "http://example.com", "--bind", &addr])
        .stderr(Stdio::piped())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(5));
}

#[test]
fn refuses_upstream_userinfo_query_and_fragment_without_echoing_them() {
    for (upstream, private) in [
        ("https://test-user@localhost/api", "test-user"),
        ("https://localhost/api?region=example", "region=example"),
        ("https://localhost/api#test-section", "test-section"),
    ] {
        // If upstream validation regresses, the invalid bind still prevents server startup.
        let output = Command::new(bin())
            .args(["--upstream", upstream, "--bind", "not-a-socket"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(5));
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("--upstream"));
        assert!(!stderr.contains(private));
    }
}

#[test]
fn invalid_startup_arguments_and_unavailable_listener_have_distinct_exit_codes() {
    let invalid = Command::new(bin())
        .args(["--upstream", "https://localhost", "--bind", "not-a-socket"])
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("invalid --bind"));

    let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut child = Command::new(bin())
        .args(["--upstream", "https://localhost", "--bind"])
        .arg(occupied.local_addr().unwrap().to_string())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("proxy did not exit when the listener was already occupied");
        }
        thread::sleep(Duration::from_millis(10));
    }
    let unavailable = child.wait_with_output().unwrap();
    assert_eq!(unavailable.status.code(), Some(6));
    assert!(String::from_utf8_lossy(&unavailable.stderr).contains("failed to bind"));
}

#[test]
fn proxy_preserves_the_base_path_and_query_for_valid_requests() {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}/provider/", upstream.server_addr());
    let proxy = ProxyProcess::start(&base, &[]);
    let handled = thread::spawn(move || {
        let request = upstream
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        let target = request.url().to_owned();
        request.respond(Response::from_string("ok")).unwrap();
        target
    });
    let response = ureq::get(format!(
        "http://{}/v1/models?format=text%2Fplain",
        proxy.addr
    ))
    .call()
    .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        handled.join().unwrap(),
        "/provider/v1/models?format=text%2Fplain"
    );
}

#[test]
fn proxy_rejects_non_origin_and_ambiguous_targets_without_connecting_upstream() {
    let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
    let canary = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(
        &format!("http://{}", upstream.local_addr().unwrap()),
        &["--upstream-timeout-secs", "1"],
    );
    let alternate = canary.local_addr().unwrap();
    for target in [
        format!("@{alternate}/v1/x"),
        format!(".{alternate}/x"),
        format!("http://{alternate}/x"),
        "/../x".into(),
        "/%2e%2e/x".into(),
        "/docs#section".into(),
    ] {
        let response = raw_request(
            &proxy.addr,
            &format!("GET {target} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"),
        );
        assert!(response.starts_with("HTTP/1.1 400"), "{target}: {response}");
    }
    for listener in [&upstream, &canary] {
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
            "a rejected request opened an upstream connection"
        );
    }
}

#[test]
fn proxy_refuses_an_invalid_target_without_requesting_a_body() {
    let proxy = ProxyProcess::start("http://127.0.0.1:1", &[]);
    let response = raw_request(
        &proxy.addr,
        "GET /docs#section HTTP/1.1\r\nHost: localhost\r\nExpect: 100-continue\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    );
    assert!(response.starts_with("HTTP/1.1 400"), "{response}");
}

#[test]
fn refuses_non_loopback_bind_without_flag() {
    let status = Command::new(bin())
        .args([
            "--upstream",
            "https://example.com",
            "--bind",
            "0.0.0.0:18787",
        ])
        .stderr(Stdio::piped())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(5));
}

#[test]
fn non_loopback_bind_requires_a_token_by_default() {
    let output = Command::new(bin())
        .env_remove("TOKENFOLD_PROXY_TOKEN")
        .args([
            "--upstream",
            "https://example.invalid",
            "--bind",
            "0.0.0.0:0",
            "--allow-non-loopback-bind",
            "--preset",
            "invalid",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(5));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("non-loopback bind requires")
    );
}

#[test]
fn proxy_strips_its_token_and_forwarded_claims_but_keeps_provider_authorization() {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{}", upstream.server_addr()),
        &[],
        &[("TOKENFOLD_PROXY_TOKEN", "unit-test-token")],
    );
    let handled = thread::spawn(move || {
        let request = upstream
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        let headers = request.headers().to_vec();
        request.respond(Response::from_string("ok")).unwrap();
        headers
    });
    let response = ureq::get(proxy.url("/v1/models"))
        .header("Authorization", "Bearer fixture")
        .header("X-TokenFold-Proxy-Token", "unit-test-token")
        .header("Forwarded", "for=127.0.0.1")
        .header("X-Forwarded-For", "127.0.0.1")
        .call()
        .unwrap();
    assert_eq!(body_text(response), "ok");
    let headers = handled.join().unwrap();
    let authorization = headers
        .iter()
        .find(|header| header.field.equiv("Authorization"))
        .unwrap();
    assert_eq!(authorization.value.as_str(), "Bearer fixture");
    for header in ["Forwarded", "X-Forwarded-For", "X-TokenFold-Proxy-Token"] {
        assert!(
            !headers
                .iter()
                .any(|item| item.field.as_str().as_str().eq_ignore_ascii_case(header))
        );
    }
}

#[test]
fn refuses_unsafe_disable_redaction() {
    let addr = free_addr();
    let status = Command::new(bin())
        .args([
            "--upstream",
            "https://example.com",
            "--bind",
            &addr,
            "--unsafe-disable-redaction",
        ])
        .stderr(Stdio::piped())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(5));
}

// ---- control routes ----

#[test]
fn launcher_stdio_publishes_the_owned_address_and_closing_stdin_shuts_down() {
    for stateless in [false, true] {
        let root = unique_temp_path("proxy_parent_pipe");
        let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let mut cmd = Command::new(bin());
        cmd.args([
            "--launch-stdio",
            "--upstream",
            &format!("http://{}", upstream.server_addr()),
            "--insecure-upstream",
            "--bind",
            "127.0.0.1:0",
            "--workers",
            "1",
            "--retrieval-backend",
            "memory",
        ])
        .env("TOKENFOLD_DATA_DIR", &root)
        .env("TOKENFOLD_ANALYTICS_ENABLED", "false")
        .env("HTTP_PROXY", "http://127.0.0.1:1")
        .env("ALL_PROXY", "http://127.0.0.1:1")
        .env_remove("NO_PROXY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
        if stateless {
            cmd.arg("--stateless");
        }
        let mut child = cmd.spawn().unwrap();
        let owner = child.stdin.take().unwrap();
        let ready = child.stdout.take().unwrap();
        let (send, recv) = std::sync::mpsc::channel();
        let reader = thread::spawn(move || {
            let mut line = String::new();
            BufReader::new(ready).read_line(&mut line).unwrap();
            send.send(line).ok();
        });
        let run: tokenfold_core::proxy_registry::ProxyRun =
            serde_json::from_str(&recv.recv_timeout(Duration::from_secs(10)).unwrap()).unwrap();
        reader.join().unwrap();
        assert!(run.bind.ip().is_loopback());
        assert_ne!(run.bind.port(), 0);
        assert_eq!(run.identity.pid, child.id());
        assert_eq!(run.identity.registered, !stateless);
        assert!(
            !run.identity.reusable,
            "parent-owned proxy must not advertise reuse"
        );
        let health: tokenfold_core::proxy_registry::ProxyIdentity =
            serde_json::from_str(&body_text(
                ureq::get(format!("http://{}/health", run.bind))
                    .call()
                    .unwrap(),
            ))
            .unwrap();
        assert_eq!(run.identity, health);
        let record = root
            .join("run")
            .join(format!("proxy-{}.json", run.bind.port()));
        assert_eq!(record.exists(), !stateless);
        if !stateless {
            let statuses = [(401, "fixture authorization"), (429, "fixture throttled")];
            let provider = thread::spawn(move || {
                for (status, body) in statuses {
                    upstream
                        .recv_timeout(Duration::from_secs(3))
                        .unwrap()
                        .unwrap()
                        .respond(Response::from_string(body).with_status_code(status))
                        .unwrap();
                }
            });
            let client: ureq::Agent = ureq::Agent::config_builder()
                .http_status_as_error(false)
                .proxy(None)
                .build()
                .into();
            for (status, body) in statuses {
                let response = client.post(format!("http://{}/v1/messages", run.bind))
                    .header("Content-Type", "application/json")
                    .send(r#"{"model":"claude-sonnet-4-6","messages":[{"role":"user","content":"fixture"}]}"#)
                    .unwrap();
                assert_eq!(response.status(), status);
                assert_eq!(body_text(response), body);
            }
            provider.join().unwrap();
        }
        drop(owner);
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "{status}");
                break;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("proxy did not stop after the owner pipe closed");
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(!record.exists());
        if !stateless {
            std::fs::remove_file(record.with_extension("lock")).unwrap();
            std::fs::remove_dir(root.join("run")).unwrap();
            std::fs::remove_dir(root).unwrap();
        } else {
            assert!(!root.exists());
        }
    }
}

#[test]
fn launcher_eof_stops_admission_and_drains_or_forces_active_requests() {
    check_shutdown(true, |child| drop(child.stdin.take().unwrap()));
}

#[cfg(unix)]
#[test]
fn unix_signals_stop_admission_and_drain_or_force_active_requests() {
    use rustix::process::{Pid, Signal, kill_process};
    for signal in [Signal::INT, Signal::TERM] {
        check_shutdown(false, |child| {
            kill_process(Pid::from_child(child), signal).unwrap()
        });
    }
}

fn check_shutdown(launcher: bool, stop: impl Fn(&mut Child)) {
    for forced in [false, true] {
        let origin = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let mut command = Command::new(bin());
        if launcher {
            command.arg("--launch-stdio").stdin(Stdio::piped());
        }
        command
            .args([
                "--workers",
                "1",
                "--queue-capacity",
                "1",
                "--stateless",
                "--bind",
                "127.0.0.1:0",
                "--upstream",
                &format!("http://{}", origin.server_addr()),
                "--insecure-upstream",
                "--no-env-proxy",
                "--shutdown-timeout-secs",
                if forced { "1" } else { "5" },
            ])
            .env_remove("TOKENFOLD_PROXY_TOKEN")
            .env_remove("TOKENFOLD_CONFIG");
        let mut proxy = ProxyProcess::spawn_configured(command);
        let mut client = TcpStream::connect(&proxy.addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        client
            .write_all(b"GET /v1/fixture HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let active = origin
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        // The interim response proves that the second request owns the queue slot.
        let mut queued = TcpStream::connect(&proxy.addr).unwrap();
        queued
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        queued.write_all(b"POST /fixture HTTP/1.1\r\nHost: localhost\r\nContent-Length: 1\r\nExpect: 100-continue\r\nConnection: close\r\n\r\n").unwrap();
        let mut interim = [0; b"HTTP/1.1 100 Continue\r\n\r\n".len()];
        queued.read_exact(&mut interim).unwrap();
        assert_eq!(&interim, b"HTTP/1.1 100 Continue\r\n\r\n");
        let start = Instant::now();
        stop(&mut proxy.child);
        let (status, headers, body) =
            small_framed_response(&mut BufReader::new(queued), "shutdown");
        assert!(status.starts_with("HTTP/1.1 503 "));
        assert!(headers.to_ascii_lowercase().contains("retry-after: 1\r\n"));
        assert_eq!(body, br#"{"error":"proxy is shutting down"}"#);
        if !forced {
            // Release the active response only after the listener has closed.
            while TcpStream::connect(&proxy.addr).is_ok() {
                assert!(
                    start.elapsed() < Duration::from_secs(3),
                    "listener still open"
                );
                thread::sleep(Duration::from_millis(10));
            }
            assert!(proxy.child.try_wait().unwrap().is_none());
            active.respond(Response::from_string("drained")).unwrap();
            let (status, _, body) = small_framed_response(&mut BufReader::new(client), "drain");
            assert!(status.starts_with("HTTP/1.1 200 "));
            assert_eq!(body, b"drained");
        }
        let status = loop {
            if let Some(status) = proxy.child.try_wait().unwrap() {
                break status;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "shutdown stalled");
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(
            status.code(),
            Some(if forced { 6 } else { 0 }),
            "{}",
            proxy.stderr_snapshot()
        );
        if forced {
            assert!(start.elapsed() >= Duration::from_secs(1));
        }
    }
}

#[test]
fn launcher_stdio_refuses_an_alternate_provider_route_before_binding() {
    let output = Command::new(bin())
        .args([
            "--launch-stdio",
            "--upstream",
            "https://example.invalid",
            "--bind",
            "127.0.0.1:0",
            "--route",
            "/v1=https://other.invalid",
            "--stateless",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(5));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("one upstream"));

    let plaintext = Command::new(bin())
        .args([
            "--launch-stdio",
            "--upstream",
            "http://example.invalid",
            "--insecure-upstream",
            "--bind",
            "127.0.0.1:0",
            "--stateless",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(plaintext.status.code(), Some(5));
    assert!(plaintext.stdout.is_empty());
    assert!(String::from_utf8_lossy(&plaintext.stderr).contains("numeric loopback"));
}

#[test]
fn registers_the_actual_bound_proxy_and_client_usage_under_the_explicit_data_root() {
    const CANARY: &str = "sk-proj-synthetic-path-canary-not-a-key";
    let root = unique_temp_path("proxy_run_root");
    let xdg = unique_temp_path("proxy_alternate_root");
    let proxy = ProxyProcess::start_with_env(
        &format!("https://example.invalid/{CANARY}/"),
        &[
            "--preset",
            "conservative",
            "--retrieval-backend",
            "memory",
            "--client-usage",
            "uncompressed",
            "--upstream-timeout-secs",
            "660",
        ],
        &[
            ("TOKENFOLD_DATA_DIR", root.to_str().unwrap()),
            ("XDG_DATA_HOME", xdg.to_str().unwrap()),
        ],
    );
    let addr: std::net::SocketAddr = proxy.addr.parse().unwrap();
    assert!(addr.port() != 0);
    let registry = root.join("run");
    let path = registry.join(format!("proxy-{}.json", addr.port()));
    let bytes = std::fs::read_to_string(&path).expect("publish the actual bound proxy");
    assert!(
        !bytes.contains(CANARY),
        "the run file must not retain the upstream path"
    );
    assert!(!xdg.join("tokenfold").join("run").exists());
    let record: serde_json::Value = serde_json::from_str(&bytes).unwrap();
    assert_eq!(record["bind"], proxy.addr);
    assert_eq!(record["pid"], proxy.child.id());
    assert_eq!(record["preset"], "conservative");
    assert_eq!(record["service"], "tokenfold-proxy");
    assert_eq!(record["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(record["reusable"], true);
    assert_eq!(record["reuse_contract"], 4);
    assert_eq!(record["uncompressed_client_usage"], true);
    assert_eq!(
        record["upstream_sha256"],
        tokenfold_core::retrieval_store::hex_sha256(
            format!("https://example.invalid/{CANARY}").as_bytes()
        ),
    );
    let health = body_text(ureq::get(proxy.url("/health")).call().unwrap());
    assert!(!health.contains(CANARY));
    let health: serde_json::Value = serde_json::from_str(&health).unwrap();
    for key in [
        "service",
        "version",
        "preset",
        "pid",
        "instance_id",
        "upstream_sha256",
        "reusable",
        "reuse_contract",
        "uncompressed_client_usage",
    ] {
        assert_eq!(health[key], record[key], "{key}");
    }
    assert_eq!(health["registered"], true);
    assert!(!record["instance_id"].as_str().unwrap().is_empty());
    let lock = path.with_extension("lock");
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock)
        .unwrap();
    assert!(
        opened.try_lock().is_err(),
        "owner holds the lock while serving"
    );
    drop(proxy);
    assert!(
        opened.try_lock().is_ok(),
        "an exited owner has released the lock"
    );
    drop(opened);
    std::fs::remove_file(path).unwrap();
    std::fs::remove_file(lock).unwrap();
    std::fs::remove_dir(registry).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn http10_content_length_does_not_allow_reuse_before_fin() {
    let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(
        &format!("http://{}", upstream.local_addr().unwrap()),
        &["--workers", "1", "--no-env-proxy"],
    );
    let fixture = thread::spawn(move || {
        let mut connections = Vec::new();
        for expected in ["first", "second"] {
            let (mut stream, _) = upstream.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let (_, _, body) =
                small_framed_response(&mut BufReader::new(&stream), "HTTP/1.0 origin");
            assert_eq!(body, expected.as_bytes());
            stream
                .write_all(b"HTTP/1.0 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .unwrap();
            // Delay FIN so a stale pool entry cannot be detected by a socket probe.
            connections.push(stream);
        }
        // Keep both sockets open until the client has consumed both responses.
        connections
    });
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    for text in ["first", "second"] {
        assert_eq!(
            body_text(client.post(proxy.url("/fixture")).send(text).unwrap()),
            "ok"
        );
    }
    fixture.join().unwrap();
}

#[test]
fn upstream_idle_pool_can_be_disabled_by_either_operator_limit() {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", upstream.server_addr());
    let client: ureq::Agent = ureq::Agent::config_builder().proxy(None).build().into();
    let fixture = thread::spawn(move || {
        (0..6)
            .map(|_| {
                let request = upstream
                    .recv_timeout(Duration::from_secs(8))
                    .unwrap()
                    .unwrap();
                let peer = *request.remote_addr().unwrap();
                request
                    .respond(Response::from_string("pool fixture"))
                    .unwrap();
                peer
            })
            .collect::<Vec<_>>()
    });
    for option in [
        None,
        Some("--upstream-pool-max-idle"),
        Some("--upstream-pool-max-idle-per-host"),
    ] {
        let mut args = vec!["--workers", "1", "--no-env-proxy"];
        if let Some(option) = option {
            args.extend([option, "0"]);
        }
        let proxy = ProxyProcess::start(&base, &args);
        for _ in 0..2 {
            assert_eq!(
                body_text(client.get(proxy.url("/v1/models")).call().unwrap()),
                "pool fixture"
            );
        }
    }
    let peers = fixture.join().unwrap();
    assert_eq!(peers[0], peers[1], "default pool must reuse the connection");
    assert_ne!(peers[2], peers[3], "zero total capacity must disable reuse");
    assert_ne!(
        peers[4], peers[5],
        "zero per-host capacity must disable reuse"
    );
}

#[test]
fn private_attempt_log_keeps_retries_and_never_echoes_request_material() {
    let root = unique_temp_path("private_attempt_log");
    std::fs::create_dir(&root).unwrap();
    let logfile = root.join("attempts.jsonl");
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", upstream.server_addr());
    let proxy = ProxyProcess::start_with_env(
        &base,
        &[
            "--no-env-proxy",
            "--workers",
            "1",
            "--retry-max-attempts",
            "1",
        ],
        &[
            ("TOKENFOLD_LOG", logfile.to_str().unwrap()),
            ("TOKENFOLD_ANALYTICS_ENABLED", "false"),
        ],
    );
    let provider = thread::spawn(move || {
        for status in [429, 200] {
            let mut request = upstream
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            std::io::copy(request.as_reader(), &mut std::io::sink()).unwrap();
            request
                .respond(
                    Response::from_string("response-canary")
                        .with_status_code(StatusCode(status))
                        .with_header(Header::from_bytes("Retry-After", "0").unwrap()),
                )
                .unwrap();
        }
    });
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    let response = client.post(proxy.url("/v1/chat/completions?path-canary=1"))
        .header("Content-Type", "application/json")
        .header("Authorization", "Bearer credential-canary")
        .header("X-TokenFold-Request-Id", "user-id-canary")
        .header("X-TokenFold-Session-Id", "session-canary")
        .send(br#"{"model":"untrusted-model-canary","messages":[{"role":"user","content":"body-canary"}]}"#.as_slice()).unwrap();
    assert_eq!(body_text(response), "response-canary");
    provider.join().unwrap();
    assert_eq!(wait_for_events(&proxy, 2).len(), 2);
    let lines = wait_for_attempt_log(&logfile, 2);
    assert!(!lines.contains("canary") && !lines.contains(&base));
    assert!(!lines.contains("\"blocks\""));
    let events: Vec<MeasurementEvent> = lines
        .lines()
        .map(|line| tokenfold_core::measurement::parse_event(line).unwrap())
        .collect();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].request_id, events[1].request_id);
    assert!(
        events
            .iter()
            .all(|event| event.session_id.is_none() && event.auth_kind.is_none())
    );
    assert_eq!([events[0].attempt, events[1].attempt], [1, 2]);
    assert_eq!(
        [events[0].upstream_status, events[1].upstream_status],
        [Some(429), Some(200)]
    );
    let stats: serde_json::Value =
        serde_json::from_str(&body_text(client.get(proxy.url("/stats")).call().unwrap())).unwrap();
    assert_eq!(stats["process"]["upstream_429"], 0);
    assert_eq!(stats["process"]["requests_processed"], 1);
    drop(proxy);
    std::fs::remove_file(logfile).unwrap();
    std::fs::remove_file(root.join("attempts.jsonl.lock")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn wire_debug_is_opt_in_and_only_records_private_request_shapes() {
    let root = unique_temp_path("wire_debug");
    std::fs::create_dir(&root).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let (upstream, sent) = spawn_echo_upstream_for(2);
    let base = format!("http://{upstream}");
    let wire = serde_json::json!({
        "model": "gpt-4o-mini",
        "messages": [{"role":"user", "content":"private-prompt-canary"}],
        "metadata": {"private-key-canary":"private-value-canary"}
    });
    let original = serde_json::to_vec_pretty(&wire).unwrap();
    let mut args = LEGACY_ENVELOPE.to_vec();
    for enabled in [false, true] {
        if enabled {
            args.extend(["--debug-dump-dir", root.to_str().unwrap()]);
        }
        let proxy = ProxyProcess::start_in_dir(&base, &args, &[], Some(&root));
        let response = ureq::post(proxy.url("/v1/chat/completions"))
            .header("Content-Type", "application/json")
            .header("Authorization", "Bearer credential-canary")
            .send(original.as_slice())
            .unwrap();
        assert_eq!(body_text(response), r#"{"echo":true}"#);
        assert_eq!(*sent.lock().unwrap(), serde_json::to_vec(&wire).unwrap());
        if enabled {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !std::fs::read(root.join("000.wire.json")).is_ok_and(|v| v.ends_with(b"}")) {
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(20));
            }
        }
        drop(proxy);
        if !enabled {
            assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
        }
    }
    let path = root.join("000.wire.json");
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(!raw.contains("canary") && !raw.contains("gpt-4o-mini"));
    let snapshot: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(snapshot["before"]["bytes"], original.len());
    assert_eq!(snapshot["after"]["bytes"], sent.lock().unwrap().len());
    for side in ["before", "after"] {
        assert!(!snapshot[side]["shape"].is_null());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o077,
            0
        );
    }
    std::fs::remove_file(path).unwrap();
    std::fs::remove_file(root.join(".tokenfold-wire.lock")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn opt_in_receipts_keep_only_metadata_for_local_and_provider_compression() {
    let root = unique_temp_path("private_receipts");
    std::fs::create_dir(&root).unwrap();
    let attempt_log = root.join("attempts.jsonl");
    let (upstream, sent) = spawn_echo_upstream();
    let base = format!("http://{upstream}");
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    let disabled = ProxyProcess::start(&base, &["--workers", "1"]);
    let post = |proxy: &ProxyProcess, route: &str, bytes: &[u8]| {
        client
            .post(proxy.url(route))
            .header("Content-Type", "application/json")
            .header("Authorization", "Bearer fixture-credential-canary")
            .header("X-TokenFold-Request-Id", "../../caller-id-canary")
            .header("X-TokenFold-Session-Id", "fixture-session-canary")
            .send(bytes)
            .unwrap()
    };
    let local = br#"{"content":"fixture-body-canary","format":"text"}"#;
    assert!(
        post(&disabled, "/v1/compress", local)
            .headers()
            .get("x-tokenfold-receipt-id")
            .is_none()
    );
    drop(disabled);
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);

    let proxy = ProxyProcess::start(
        &base,
        &[
            "--workers",
            "1",
            "--observations",
            "--observation-min-content-bytes",
            "0",
            "--receipts-dir",
            root.to_str().unwrap(),
            "--log-file",
            attempt_log.to_str().unwrap(),
        ],
    );
    let local = post(&proxy, "/v1/compress", local);
    let local_id = local.headers()["x-tokenfold-receipt-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let local_digest = local.headers()["x-tokenfold-feature-digest"].clone();
    let _ = body_text(local);
    let mut wire = chat_with_one_tool_result();
    wire["model"] = "provider-model-canary".into();
    wire["messages"][1]["tool_calls"][0]["function"]["name"] = "provider-tool-canary".into();
    let raw = wire["messages"][2]["content"].as_str().unwrap();
    let mut value: serde_json::Value = serde_json::from_str(raw).unwrap();
    value["marker"] = "provider-body-canary".into();
    wire["messages"][2]["content"] = serde_json::to_string_pretty(&value).unwrap().into();
    let original = wire.to_string();
    let provider = post(&proxy, "/v1/chat/completions", original.as_bytes());
    let provider_id = provider.headers()["x-tokenfold-receipt-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let provider_digest = provider.headers()["x-tokenfold-feature-digest"].clone();
    assert_eq!(body_text(provider), r#"{"echo":true}"#);
    assert_ne!(*sent.lock().unwrap(), original.as_bytes());
    assert_ne!(local_id, provider_id);
    let lines = wait_for_attempt_log(&attempt_log, 1);
    assert_eq!(lines.lines().count(), 1);
    let event = tokenfold_core::measurement::parse_event(&lines).unwrap();
    assert_eq!(event.request_id, provider_id);
    assert_eq!(
        event.feature_digest.as_deref(),
        Some(provider_digest.to_str().unwrap())
    );
    for (id, surface, digest) in [
        (local_id, "local", local_digest),
        (provider_id, "provider", provider_digest),
    ] {
        assert!(id.len() == 16 && id.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let path = root.join(format!("{id}.receipt.json"));
        let raw = wait_for_receipt(&path);
        assert!(!raw.contains("canary") && !raw.contains("queue_status"));
        let receipt: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(receipt["request_id"], id);
        assert_eq!(receipt["surface"], surface);
        let digest = digest.to_str().unwrap();
        assert_eq!(digest.len(), 64);
        assert_eq!(receipt["feature_digest"].as_str(), Some(digest));
        assert!(receipt["original_tokens"].as_u64().unwrap() > 0);
        if surface == "provider" {
            assert!(receipt["saved_tokens"].as_u64().unwrap() > 0);
        }
        std::fs::remove_file(path).unwrap();
    }
    drop(proxy);
    std::fs::remove_file(root.join(".tokenfold-receipts.lock")).unwrap();
    std::fs::remove_file(attempt_log.with_extension("jsonl.lock")).unwrap();
    std::fs::remove_file(attempt_log).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn provider_receipts_skip_passthrough_count_observe_and_failed_sends() {
    let root = unique_temp_path("declined_receipts");
    std::fs::create_dir(&root).unwrap();
    let (upstream, _) = spawn_echo_upstream_for(3);
    let base = format!("http://{upstream}");
    let mut args = vec!["--workers", "1", "--receipts-dir", root.to_str().unwrap()];
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    let post = |proxy: &ProxyProcess, path, body: &[u8], status| {
        let response = client
            .post(proxy.url(path))
            .header("Content-Type", "application/json")
            .send(body)
            .unwrap();
        assert!(!response.headers().contains_key("x-tokenfold-savings-pct"));
        assert_eq!(response.status(), status);
        assert!(
            response.headers().get("x-tokenfold-receipt-id").is_none(),
            "unexpected receipt on {path}"
        );
        body_text(response);
    };
    let proxy = ProxyProcess::start(&base, &args);
    let simple = br#"{"model":"gpt-4o","messages":[{"role":"user","content":"hi"}]}"#;
    post(&proxy, "/v1/chat/completions", simple, 200);
    post(&proxy, "/v1/messages/count_tokens", simple, 200);
    drop(proxy);
    let mut request = chat_with_one_tool_result();
    let tool: serde_json::Value =
        serde_json::from_str(request["messages"][2]["content"].as_str().unwrap()).unwrap();
    request["messages"][2]["content"] = serde_json::to_string_pretty(&tool).unwrap().into();
    let payload = request.to_string();
    args.push("--observe");
    let observe = ProxyProcess::start(&base, &args);
    post(&observe, "/v1/chat/completions", payload.as_bytes(), 200);
    drop(observe);
    args.pop();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let failing = format!("http://{}", listener.local_addr().unwrap());
    let upstream = thread::spawn(move || drop(receive_fixture_request(&listener)));
    let proxy = ProxyProcess::start(&failing, &args);
    post(&proxy, "/v1/chat/completions", payload.as_bytes(), 502);
    upstream.join().unwrap();
    drop(proxy);
    std::fs::remove_file(root.join(".tokenfold-receipts.lock")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn custom_transport_or_lifetime_proxies_do_not_offer_launcher_reuse() {
    let attempt_log = unique_temp_path("no_reuse_log").with_extension("jsonl");
    for args in [
        ["--route", "/v1=https://other.invalid"],
        ["--route-header", "Authorization=ENV:TF_FIXTURE_REUSE_AUTH"],
        ["--idle-exit-secs", "60"],
        ["--cache-mode", "token"],
        ["--upstream-timeout-secs", "60"],
        ["--connect-timeout-secs", "3"],
        ["--response-timeout-secs", "3"],
        ["--stream-timeout-secs", "3"],
        ["--upstream-pool-max-idle", "0"],
        ["--upstream-pool-max-idle-per-host", "1"],
        ["--retry-max-attempts", "1"],
        ["--max-body-bytes", "67108864"],
        ["--max-body-bytes", "134217728"],
        ["--max-compress-bytes", "0"],
        ["--max-compress-bytes", "524288"],
        ["--disable", "json_minify"],
        ["--compressors", "json_minify"],
        ["--http-proxy", "http://127.0.0.1:1"],
        ["--log-file", attempt_log.to_str().unwrap()],
    ] {
        let proxy = ProxyProcess::start_with_env(
            "https://example.invalid",
            &args,
            &[("TF_FIXTURE_REUSE_AUTH", "Bearer fixture-reuse-auth")],
        );
        let health: tokenfold_core::proxy_registry::ProxyIdentity =
            serde_json::from_str(&body_text(ureq::get(proxy.url("/health")).call().unwrap()))
                .unwrap();
        assert!(health.registered);
        assert!(!health.reusable, "{args:?}");
    }
    std::fs::remove_file(attempt_log.with_extension("jsonl.lock")).unwrap();
    std::fs::remove_file(attempt_log).unwrap();
}

#[test]
fn proxy_offers_launcher_reuse_only_at_the_matching_exchange_default() {
    use tokenfold_core::proxy_registry::{LAUNCH_REUSE_CONTRACT, ProxyIdentity};

    for (usage, seconds, reusable) in [
        ("uncompressed", "300", false),
        ("uncompressed", "660", true),
        ("provider", "300", true),
        ("provider", "660", false),
    ] {
        let proxy = ProxyProcess::start(
            "https://example.invalid",
            &["--client-usage", usage, "--upstream-timeout-secs", seconds],
        );
        let health: ProxyIdentity =
            serde_json::from_str(&body_text(ureq::get(proxy.url("/health")).call().unwrap()))
                .unwrap();
        assert!(health.registered);
        assert_eq!(
            health.reusable, reusable,
            "usage={usage}, seconds={seconds}"
        );
        assert_eq!(
            health.reuse_contract,
            reusable.then_some(LAUNCH_REUSE_CONTRACT)
        );
    }
}

#[test]
fn compression_deadline_proxies_do_not_offer_launcher_reuse() {
    for deadline in ["0", "20"] {
        let proxy = ProxyProcess::start_with_env(
            "https://example.invalid",
            &[],
            &[("TOKENFOLD_POLICY_DEADLINE_MS", deadline)],
        );
        let health: tokenfold_core::proxy_registry::ProxyIdentity =
            serde_json::from_str(&body_text(ureq::get(proxy.url("/health")).call().unwrap()))
                .unwrap();
        assert!(health.registered);
        assert!(!health.reusable, "deadline {deadline} cannot be offered");
        assert!(health.reuse_contract.is_none());
    }
}

#[test]
fn custom_ca_bundle_and_ambient_trust_do_not_offer_launcher_reuse() {
    let bundle = unique_temp_path("proxy_reuse_ca").with_extension("pem");
    let mut params = rcgen::CertificateParams::default();
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let ca =
        rcgen::CertifiedIssuer::self_signed(params, rcgen::KeyPair::generate().unwrap()).unwrap();
    std::fs::write(&bundle, ca.pem()).unwrap();
    let path = bundle.to_str().unwrap();
    let cases = [
        ("--ca-bundle", &["--ca-bundle", path][..], &[][..]),
        ("SSL_CERT_FILE", &[][..], &[("SSL_CERT_FILE", path)][..]),
        ("SSL_CERT_DIR", &[][..], &[("SSL_CERT_DIR", "")][..]),
    ];
    let results = cases.map(|(setting, args, env)| {
        let proxy = ProxyProcess::start_with_env("https://example.invalid", args, env);
        let health: tokenfold_core::proxy_registry::ProxyIdentity =
            serde_json::from_str(&body_text(ureq::get(proxy.url("/health")).call().unwrap()))
                .unwrap();
        (setting, health)
    });
    std::fs::remove_file(bundle).unwrap();
    for (setting, health) in results {
        assert!(health.registered);
        assert!(!health.reusable, "{setting} cannot be offered for reuse");
        assert!(health.reuse_contract.is_none());
    }
}

#[test]
fn idle_exit_waits_for_active_traffic_and_removes_the_registry_record() {
    let root = unique_temp_path("proxy_idle_exit");
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let mut proxy = ProxyProcess::start_with_env(
        &format!("http://{}", upstream.server_addr()),
        &[
            "--idle-exit-secs",
            "1",
            "--workers",
            "1",
            "--retrieval-backend",
            "memory",
        ],
        &[("TOKENFOLD_DATA_DIR", root.to_str().unwrap())],
    );
    let addr: std::net::SocketAddr = proxy.addr.parse().unwrap();
    let record = root.join("run").join(format!("proxy-{}.json", addr.port()));
    let (received, wait_received) = std::sync::mpsc::channel();
    let (release, wait_release) = std::sync::mpsc::channel();
    let provider = thread::spawn(move || {
        let request = upstream
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        received.send(()).unwrap();
        wait_release.recv_timeout(Duration::from_secs(5)).unwrap();
        request.respond(Response::from_string("done")).unwrap();
    });
    let url = proxy.url("/v1/fixture");
    let request = thread::spawn(move || body_text(ureq::post(url).send("fixture").unwrap()));
    wait_received.recv_timeout(Duration::from_secs(5)).unwrap();
    thread::sleep(Duration::from_millis(1300));
    assert!(
        proxy.child.try_wait().unwrap().is_none(),
        "the active call exceeded the idle limit"
    );
    assert!(record.is_file());
    release.send(()).unwrap();
    assert_eq!(request.join().unwrap(), "done");
    provider.join().unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    let health = proxy.url("/health");
    let client: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_millis(250)))
        .build()
        .into();
    let exit = loop {
        if let Some(status) = proxy.child.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "health polling must not keep an idle proxy alive"
        );
        let _ = client.get(&health).call();
        thread::sleep(Duration::from_millis(100));
    };
    assert!(exit.success());
    assert!(!record.exists(), "normal idle exit removes the run file");
    std::fs::remove_file(record.with_extension("lock")).unwrap();
    std::fs::remove_dir(record.parent().unwrap()).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn stateless_proxy_does_not_create_run_files_or_analytics() {
    let root = unique_temp_path("proxy_stateless_root");
    let ledger = root.join("analytics.jsonl");
    let proxy = ProxyProcess::start_with_env(
        "https://example.invalid",
        &["--stateless"],
        &[
            ("TOKENFOLD_DATA_DIR", root.to_str().unwrap()),
            ("TOKENFOLD_ANALYTICS_ENABLED", "true"),
            ("TOKENFOLD_ANALYTICS_LEDGER_DB", ledger.to_str().unwrap()),
        ],
    );
    let health = body_text(ureq::get(proxy.url("/health")).call().unwrap());
    let health: serde_json::Value = serde_json::from_str(&health).unwrap();
    assert_eq!(health["registered"], false);
    let response = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .send(r#"{"content":"{ \"rows\": [ 1, 2 ] }"}"#.as_bytes())
        .unwrap();
    assert_eq!(response.status(), 200);
    drop(proxy);
    assert!(
        !root.exists(),
        "stateless proxy must not persist local state"
    );
}

#[test]
fn stateless_refuses_explicit_persistent_storage_before_opening_it() {
    let path = unique_temp_path("stateless_no_store");
    let name = path.to_str().unwrap();
    for options in [
        ["--retrieval-store-path", name],
        ["--observation-ledger-path", name],
        ["--log-file", name],
        ["--receipts-dir", name],
        ["--retrieval-backend", "filesystem"],
        ["--fidelity", "reversible"],
    ] {
        let output = Command::new(bin())
            .args(["--upstream", "https://example.invalid", "--stateless"])
            .args(options)
            .env_remove("TOKENFOLD_CONFIG")
            .env_remove("TOKENFOLD_PROXY_CONFIG")
            .env("TOKENFOLD_DATA_DIR", &path)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains("--stateless cannot use"));
        assert!(!path.exists());
    }
}

#[test]
fn livez_and_health_respond_ok() {
    let proxy = ProxyProcess::start("https://example.invalid/internal-prefix", &[]);
    let livez = ureq::get(proxy.url("/livez")).call().unwrap();
    assert_eq!(livez.status(), 200);
    let health = ureq::get(proxy.url("/health")).call().unwrap();
    assert_eq!(health.status(), 200);
    let details: serde_json::Value = serde_json::from_str(&body_text(health)).unwrap();
    assert_eq!(details["upstream"], "example.invalid");
    assert_eq!(details["mode"], "compress");
    assert!(details["uptime_secs"].is_u64());
    assert!(details.get("service_profile").is_none());
    assert_eq!(details["version"], env!("CARGO_PKG_VERSION"));
}

#[test]
fn health_distinguishes_forwarding_mode_and_explicit_service_profile() {
    for (args, mode, profile) in [
        (vec!["--no-compress"], "passthrough", None),
        (vec!["--observe"], "observe", None),
        (vec!["--client-usage", "uncompressed"], "compress", None),
        (
            vec!["--client-usage", "uncompressed", "--claude-service"],
            "compress",
            Some("claude"),
        ),
    ] {
        let proxy = ProxyProcess::start("https://api.anthropic.com", &args);
        let health = ureq::get(proxy.url("/health")).call().unwrap();
        let details: serde_json::Value = serde_json::from_str(&body_text(health)).unwrap();
        assert_eq!(details["mode"], mode);
        assert_eq!(details["service_profile"].as_str(), profile);
    }
}

fn proxy_healthcheck_command(scratch: &Path) -> Command {
    let mut cmd = Command::new(bin());
    cmd.arg("--healthcheck")
        .current_dir(scratch)
        .env("TOKENFOLD_CONFIG_DIR", scratch)
        .env("TOKENFOLD_DATA_DIR", scratch.join("state"))
        .env_remove("TOKENFOLD_CONFIG")
        .env_remove("TOKENFOLD_PROXY_CONFIG")
        .env_remove("TOKENFOLD_PROXY_UPSTREAM");
    cmd
}

#[test]
fn proxy_healthcheck_checks_locally_without_starting_proxy_state() {
    let scratch = unique_temp_path("healthcheck_local");
    std::fs::create_dir(&scratch).unwrap();
    let proxy = ProxyProcess::start("https://example.invalid", &[]);
    let port = proxy.addr.parse::<std::net::SocketAddr>().unwrap().port();
    let gateway = TcpListener::bind("127.0.0.1:0").unwrap();
    gateway.set_nonblocking(true).unwrap();
    let fake_proxy = format!("http://{}", gateway.local_addr().unwrap());

    let healthy = proxy_healthcheck_command(&scratch)
        .env("TOKENFOLD_PROXY_BIND", &proxy.addr)
        .env("HTTP_PROXY", &fake_proxy)
        .env("http_proxy", &fake_proxy)
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .output()
        .unwrap();
    assert_eq!(healthy.status.code(), Some(0), "{healthy:?}");
    assert!(healthy.stdout.is_empty());
    assert_eq!(
        gateway.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    let config = scratch.join("proxy.toml");
    std::fs::write(&config, format!("[proxy]\nbind = {:?}\n", proxy.addr)).unwrap();
    let configured = proxy_healthcheck_command(&scratch)
        .arg("--config")
        .arg(&config)
        .env_remove("TOKENFOLD_PROXY_BIND")
        .output()
        .unwrap();
    assert_eq!(configured.status.code(), Some(0), "{configured:?}");
    let inherited = proxy_healthcheck_command(&scratch)
        .arg("--config")
        .arg(&config)
        .env("TOKENFOLD_PROXY_BIND", "127.0.0.1:0")
        .output()
        .unwrap();
    assert_eq!(inherited.status.code(), Some(1), "{inherited:?}");

    let wildcard = proxy_healthcheck_command(&scratch)
        .arg("--config")
        .arg(&config)
        .env("TOKENFOLD_PROXY_BIND", "127.0.0.1:0")
        .args(["--bind", &format!("0.0.0.0:{port}")])
        .output()
        .unwrap();
    assert_eq!(wildcard.status.code(), Some(0), "{wildcard:?}");

    drop(proxy);
    let stopped = proxy_healthcheck_command(&scratch)
        .args(["--bind", &format!("127.0.0.1:{port}")])
        .output()
        .unwrap();
    assert_eq!(stopped.status.code(), Some(1), "{stopped:?}");
    assert!(stopped.stdout.is_empty());
    assert!(!scratch.join("state").exists());
    std::fs::remove_file(config).unwrap();
    std::fs::remove_dir(scratch).unwrap();
}

#[test]
fn proxy_healthcheck_retains_configuration_error_exit() {
    let scratch = unique_temp_path("healthcheck_config_error");
    std::fs::create_dir(&scratch).unwrap();
    let config = scratch.join("invalid.toml");
    std::fs::write(&config, "[proxy]\nbind = [\n").unwrap();
    let output = proxy_healthcheck_command(&scratch)
        .arg("--config")
        .arg(&config)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(5), "{output:?}");
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("parse trusted proxy config"));
    assert!(!scratch.join("state").exists());
    std::fs::remove_file(config).unwrap();
    std::fs::remove_dir(scratch).unwrap();
}

#[test]
fn proxy_healthcheck_refuses_non_identity_oversized_and_redirect_responses() {
    let scratch = unique_temp_path("healthcheck_refusals");
    std::fs::create_dir(&scratch).unwrap();
    let redirect_target = TcpListener::bind("127.0.0.1:0").unwrap();
    redirect_target.set_nonblocking(true).unwrap();
    let mut oversized = r#"{"status":"ok","service":"tokenfold-proxy"}"#.to_owned();
    oversized.push_str(&" ".repeat(4096));

    for (status, body) in [(200, r#"{"status":"ok"}"#), (200, &oversized), (302, "")] {
        let peer = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let bind = peer.server_addr().to_string();
        let body = body.to_owned();
        let location = format!("http://{}/health", redirect_target.local_addr().unwrap());
        let serving = thread::spawn(move || {
            let Some(request) = peer.recv_timeout(Duration::from_secs(3)).unwrap() else {
                return false;
            };
            assert_eq!(request.url(), "/health");
            let mut response = Response::from_string(body).with_status_code(status);
            if status == 302 {
                response.add_header(Header::from_bytes("Location", location.as_bytes()).unwrap());
            }
            // The bounded client may already have closed on the oversized response.
            let _ = request.respond(response);
            true
        });
        let output = proxy_healthcheck_command(&scratch)
            .args(["--bind", &bind])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{status} {output:?}");
        assert!(output.stdout.is_empty());
        assert!(serving.join().unwrap());
    }
    assert_eq!(
        redirect_target.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(!scratch.join("state").exists());
    std::fs::remove_dir(scratch).unwrap();
}

fn host_feature_digest(proxy: &ProxyProcess) -> String {
    let get = |path| {
        let response = ureq::get(proxy.url(path)).call().unwrap();
        let details: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
        details["feature_digest"].clone()
    };
    let health = get("/health");
    assert_eq!(get("/stats?window=1d"), health);
    let digest = health.as_str().expect("proxy feature digest");
    assert_eq!(digest.len(), 64);
    assert!(
        digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    );
    digest.to_owned()
}

#[test]
fn proxy_feature_digest_tracks_host_policy_not_upstream() {
    let digest =
        |upstream, flags: &[&str]| host_feature_digest(&ProxyProcess::start(upstream, flags));
    let default = digest("https://example.invalid/base", &[]);
    assert_eq!(default, digest("https://different.invalid/elsewhere", &[]));
    assert_ne!(
        default,
        digest("https://example.invalid", &["--no-compress"])
    );
    assert_eq!(
        default,
        digest("https://example.invalid", &["--observations"])
    );
    assert_ne!(
        default,
        digest("https://example.invalid", &["--cache-mode", "token"])
    );
    assert_ne!(
        default,
        digest("https://example.invalid", &["--max-compress-bytes", "10"])
    );
}

#[test]
fn health_and_startup_hide_a_secret_shaped_upstream_host() {
    let key = "sk-proj-synthetic-health-host-not-a-key";
    let proxy = ProxyProcess::start(&format!("https://{key}.example.invalid/base"), &[]);
    for path in ["/health", "/readyz"] {
        let response = ureq::get(proxy.url(path)).call().unwrap();
        let details: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
        assert_eq!(details["upstream"], "upstream");
        assert_eq!(details["version"], env!("CARGO_PKG_VERSION"));
    }
    assert!(!proxy.stderr_snapshot().contains(key));
}

// ---- /v1/compress ----

fn golden_client() -> ureq::Agent {
    // Cold debug tokenizers on hosted Intel Macs can take over five seconds.
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .into()
}

#[test]
fn compress_route_matches_the_lossless_sdk_goldens_and_receipts() {
    let fixtures: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/sdk-prepare/lossless.json"
    ))
    .unwrap();
    let config = unique_temp_path("lossless_parity_config");
    let proxy = ProxyProcess::start_with_env(
        "https://example.invalid",
        &[],
        &[("TOKENFOLD_CONFIG_DIR", config.to_str().unwrap())],
    );
    let client = golden_client();
    for fixture in fixtures {
        let call = &fixture["call"];
        let label = fixture["name"].as_str().unwrap();
        let input = &call["input"];
        let text = input["text"]
            .as_str()
            .map_or_else(|| input["value"].to_string(), str::to_owned);
        let body = serde_json::json!({
            "content": text,
            "format": call["options"]["format"].as_str().unwrap_or("json"),
            "representation": call["options"]["representation"].as_str().unwrap_or("json"),
            "fidelity": "lossless"
        });
        let oracle: serde_json::Value =
            serde_json::from_str(&tokenfold_core::sdk::prepare_json(&call.to_string()).unwrap())
                .unwrap();
        assert_eq!(oracle["output"], fixture["expected"]["output"], "{label}");
        let reply = client
            .post(proxy.url("/v1/compress"))
            .header("Content-Type", "application/json")
            .send(body.to_string().as_bytes())
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        assert_eq!(reply.status(), 200, "{label}");
        assert_eq!(
            reply.headers()["x-tokenfold-feature-digest"]
                .to_str()
                .unwrap(),
            oracle["receipt"]["feature_digest"].as_str().unwrap(),
            "{label}"
        );
        let result: serde_json::Value = serde_json::from_str(&body_text(reply)).unwrap();
        assert_eq!(result["content"], oracle["output"], "{label}");
        assert_eq!(result["report"], oracle["receipt"], "{label}");
    }
}

#[test]
fn compress_route_explicit_provider_formats_match_sdk_unit_goldens() {
    let fixtures: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/sdk-prepare/requests.json"
    ))
    .unwrap();
    let config = unique_temp_path("provider_parity_config");
    let proxy = ProxyProcess::start_with_env(
        "http://127.0.0.1:1",
        &[],
        &[("TOKENFOLD_CONFIG_DIR", config.to_str().unwrap())],
    );
    let client = golden_client();
    for fixture in fixtures {
        let call = &fixture["call"];
        let label = fixture["name"].as_str().unwrap();
        let oracle: serde_json::Value = serde_json::from_str(
            &tokenfold_adapters::sdk::prepare_request_json(&call.to_string()).unwrap(),
        )
        .unwrap();
        assert_eq!(oracle["output"], fixture["expected"]["output"], "{label}");
        let args = serde_json::json!({
            "content": call["request"],
            "format": provider_parity::format(call),
            "fidelity": "lossless"
        });
        let response = client
            .post(proxy.url("/v1/compress"))
            .header("Content-Type", "application/json")
            .send(args.to_string().as_bytes())
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        assert_eq!(response.status(), 200, "{label}");
        let digest = response.headers()["x-tokenfold-feature-digest"].clone();
        let result: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
        assert_eq!(result["content"], oracle["output"], "{label}: HTTP bytes");
        provider_parity::assert_receipt(&result["report"], &oracle["receipt"], label);
        assert_eq!(
            digest.to_str().unwrap(),
            result["report"]["feature_digest"].as_str().unwrap()
        );
    }
}

#[test]
fn compress_route_explicit_shape_selects_each_provider_without_forwarding() {
    let fixtures: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/sdk-prepare/requests.json"
    ))
    .unwrap();
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(
        &format!("http://{}", upstream.server_addr()),
        &["--workers", "1"],
    );
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(5)))
        .http_status_as_error(false)
        .build()
        .into();
    let submit_with_mode = |body: serde_json::Value, bypass| {
        let request = client
            .post(proxy.url("/v1/compress"))
            .header("Content-Type", "application/json");
        let request = if bypass {
            request.header("X-TokenFold-Mode", "passthrough")
        } else {
            request
        };
        let response = request.send(body.to_string().as_bytes()).unwrap();
        let status = response.status().as_u16();
        (
            status,
            serde_json::from_str::<serde_json::Value>(&body_text(response)).unwrap(),
        )
    };
    let submit = |body| submit_with_mode(body, false);
    for fixture in &fixtures {
        let (status, result) = submit(serde_json::json!({
            "shape": fixture["call"]["protocol"], "content": fixture["call"]["request"]
        }));
        assert_eq!(status, 200, "{}: {result}", fixture["name"]);
        assert_eq!(
            result["content"], fixture["expected"]["output"],
            "{}",
            fixture["name"]
        );
    }
    let responses_media = r#"{"model":"gpt-4o","messages":[],"input":[
        {"type":"message","role":"user","content":[
            { "type":"input_audio", "input_audio":{"data":"QQ\u003d\u003d","format":"wav"} },
            { "type":"input_file", "file_id":"opaque-file" }
        ]}
    ]}"#;
    let request = serde_json::json!({
        "shape": "openai_responses",
        "content": responses_media,
        "target_tokens": 4000
    });
    let (status, result) = submit(request.clone());
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["content"], responses_media);
    assert_eq!(
        result["report"]["passthrough"],
        serde_json::json!([{
            "kind":"audio",
            "path":"/input/0/content/0",
            "token_count":{"basis":"unavailable","tokens":null}
        },{
            "kind":"document",
            "path":"/input/0/content/1",
            "token_count":{"basis":"unavailable","tokens":null}
        }]),
        "the local baseline must use the explicit Responses shape before budget admission"
    );
    assert_eq!(result["report"]["estimator"]["is_exact"], false);

    for invalid in [
        r#"{"input":["private-audio-canary"]"#,
        r#"{"input":[],"input":"private-audio-canary"}"#,
        r#"{"messages":[{"role":"user","content":"private-audio-canary"}]}"#,
    ] {
        let (status, rejected) = submit_with_mode(
            serde_json::json!({"shape":"openai_responses", "content":invalid}),
            true,
        );
        assert_eq!(status, 422);
        assert!(rejected.get("content").is_none());
        assert!(!rejected.to_string().contains("private-audio-canary"));
    }
    let (status, bypass) = submit_with_mode(request, true);
    assert_eq!(status, 200, "{bypass}");
    assert_eq!(bypass["content"], responses_media);
    assert_eq!(bypass["report"]["bypass"]["reason"], "client_bypass");
    assert_eq!(
        bypass["report"]["passthrough"], result["report"]["passthrough"],
        "a bypass still needs the explicit Responses shape for media accounting"
    );
    assert_eq!(bypass["report"]["estimator"]["is_exact"], false);

    let (status, result) = submit(serde_json::json!({
        "shape": "openai_chat", "messages": [{"role":"user","content":"keep this"}]
    }));
    assert_eq!(status, 200);
    assert_eq!(result["messages"][0]["content"], "keep this");
    let thinking =
        r#"{ "type":"thinking", "thinking":"fixture\/\u0061", "signature":"sig\/\u0062" }"#;
    let signed = format!(r#"{{"messages":[{{"role":"assistant","content":[{thinking}]}}]}}"#);
    for fidelity in ["lossless", "reversible"] {
        let (status, result) = submit(serde_json::json!({
            "shape":"anthropic_messages", "content":signed, "fidelity":fidelity
        }));
        assert_eq!(status, 200, "{fidelity}: {result}");
        assert!(result["content"].as_str().unwrap().contains(thinking));
    }
    let parsed: serde_json::Value = serde_json::from_str(&signed).unwrap();
    assert_eq!(
        submit(serde_json::json!({"shape":"anthropic_messages", "messages":parsed["messages"]})).0,
        422
    );
    for protected in [
        "sk-FIXTURE1234509876abcdefghijklmnopqrstuvwxyz",
        r"s\u006b-FIXTURE1234509876abcdefghijklmnopqrstuvwxyz",
    ] {
        let (status, result) = submit(serde_json::json!({
            "shape":"anthropic_messages", "content":signed.replace(r"fixture\/\u0061", protected)
        }));
        assert_eq!(status, 422);
        assert!(!result.to_string().contains("FIXTURE1234509876"));
    }
    let duplicate = client
        .post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .send(br#"{"shape":"openai_chat","shape":"anthropic_messages","messages":[]}"#.as_slice())
        .unwrap();
    assert_eq!(duplicate.status(), 422);
    for invalid in [
        serde_json::json!({"shape":"private-shape-canary", "content":"{}"}),
        serde_json::json!({"shape":false, "content":"{}"}),
        serde_json::json!({"shape":"openai_chat", "content":"{}", "format":"json"}),
        serde_json::json!({"shape":"openai_responses", "messages":[]}),
        serde_json::json!({"shape":"openai_chat", "content":r#"{"input":"private-shape-canary"}"#}),
        serde_json::json!({"shape":"anthropic_messages", "content":r#"{"messages":[],"messages":[]}"#}),
    ] {
        let (status, result) = submit(invalid);
        assert_eq!(status, 422, "{result}");
        assert!(!result.to_string().contains("private-shape-canary"));
    }
    assert!(
        upstream
            .recv_timeout(Duration::from_millis(25))
            .unwrap()
            .is_none()
    );
}

#[test]
fn compress_route_shrinks_repetitive_content_and_reports_savings() {
    let proxy = ProxyProcess::start("https://example.invalid", &[]);
    let long_text = "the quick brown fox jumps over the lazy dog. ".repeat(200);
    let body = serde_json::json!({"content": long_text, "target_tokens": 5});
    let response = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .send(&serde_json::to_vec(&body).unwrap())
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.headers().get("x-tokenfold-status").is_some());
    let digest = response.headers()["x-tokenfold-feature-digest"].clone();
    let mut response = response;
    let mut text = String::new();
    response
        .body_mut()
        .as_reader()
        .read_to_string(&mut text)
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(value.get("report").is_some());
    assert_eq!(
        value["report"]["feature_digest"].as_str(),
        digest.to_str().ok()
    );
}

#[test]
fn gateway_usage_joins_one_private_turn_only_when_analytics_is_enabled() {
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    let post = |proxy: &ProxyProcess, path: &str, body: &str| {
        client
            .post(proxy.url(path))
            .header("Content-Type", "application/json")
            .send(body.as_bytes())
            .unwrap()
    };
    let compress = |proxy: &ProxyProcess| {
        let response = post(
            proxy,
            "/v1/compress",
            r#"{"content":"private-gateway-prompt"}"#,
        );
        assert_eq!(response.status(), 200);
        serde_json::from_str::<serde_json::Value>(&body_text(response)).unwrap()
    };
    let usage = |id: &str| {
        serde_json::json!({
            "turn_id": id,
            "provider_usage": {"prompt_tokens":10, "completion_tokens":2, "total_tokens":12}
        })
        .to_string()
    };
    let unknown = usage("0123456789abcdef0123456789abcdef");
    let disabled = ProxyProcess::start("https://example.invalid", &[]);
    assert!(compress(&disabled).get("turn_id").is_none());
    assert_eq!(post(&disabled, "/v1/usage", &unknown).status(), 403);
    drop(disabled);

    let ledger = unique_temp_path("gateway_usage").with_extension("db");
    let proxy = ProxyProcess::start_with_env(
        "https://example.invalid",
        &[],
        &[
            ("TOKENFOLD_ANALYTICS_ENABLED", "true"),
            ("TOKENFOLD_ANALYTICS_LEDGER_DB", ledger.to_str().unwrap()),
        ],
    );
    let compressed = compress(&proxy);
    let id = compressed["turn_id"].as_str().unwrap();
    assert_eq!(id.len(), 32);
    assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
    let valid = usage(id);
    let check = |body: &str, status: u16| {
        let response = post(&proxy, "/v1/usage", body);
        assert_eq!(response.status(), status);
        assert!(!body_text(response).contains(id));
    };
    check(&unknown, 404);
    for invalid in [
        "{}",
        r#"{"prompt_tokens":-1}"#,
        r#"{"prompt_tokens":10,"private":1}"#,
        r#"{"prompt_tokens":1,"prompt_tokens":10}"#,
    ] {
        check(
            &format!(r#"{{"turn_id":"{id}","provider_usage":{invalid}}}"#),
            400,
        );
    }
    check(&valid.replacen('{', r#"{"private":1,"#, 1), 400);
    check(&valid, 200);
    check(&valid, 404);
    let rows = tokenfold_core::stats::LedgerStore::new(&ledger)
        .read_all()
        .unwrap();
    assert_eq!(rows.len(), 1);
    let recorded = rows[0].provider_usage.unwrap();
    assert_eq!(recorded.prompt_tokens, Some(10));
    assert_eq!(recorded.completion_tokens, Some(2));
    assert_eq!(recorded.total_tokens, Some(12));
    for text in [
        std::fs::read_to_string(&ledger).unwrap(),
        proxy.stderr_snapshot(),
    ] {
        assert!(!text.contains(id));
        assert!(!text.contains("private-gateway-prompt"));
    }
    drop(proxy);
    std::fs::remove_file(ledger.with_extension("db.lock")).ok();
    std::fs::remove_file(ledger).unwrap();
}

#[test]
fn compress_route_accepts_explicit_generic_json() {
    let proxy = ProxyProcess::start("https://example.invalid", &[]);
    let body = serde_json::json!({"content": "{ \"a\" : [ 1, 2 ] }", "format": "json"});
    let response = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .send(body.to_string().as_bytes())
        .unwrap();
    assert_eq!(response.headers()["x-tokenfold-format"], "json");
    let value: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
    assert_eq!(value["report"]["format"], "json");
    let content: serde_json::Value =
        serde_json::from_str(value["content"].as_str().unwrap()).unwrap();
    assert_eq!(content, serde_json::json!({"a": [1, 2]}));
}

#[test]
fn compress_route_keeps_malformed_content_but_rejects_a_malformed_api_envelope() {
    let proxy = ProxyProcess::start("https://example.invalid", &[]);
    let content = "{ \"items\": [1, 2,";
    for format in ["auto", "json"] {
        let body = serde_json::json!({"format": format, "content": content}).to_string();
        let response = ureq::post(proxy.url("/v1/compress"))
            .header("Content-Type", "application/json")
            .send(body.as_bytes())
            .unwrap();
        assert_eq!(
            response.headers()["x-tokenfold-skip-reason"],
            "invalid_json"
        );
        let payload: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
        assert_eq!(payload["content"], content);
        assert_eq!(payload["report"]["bypass"]["reason"], "invalid_json");
        assert!(payload["report"]["retrieval"].is_null());
    }
    let response = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .send(content.as_bytes());
    assert!(matches!(response, Err(ureq::Error::StatusCode(400))));
}

#[test]
fn compress_route_auto_format_matches_shared_rules() {
    let proxy = ProxyProcess::start("https://example.invalid", &[]);
    for (content, expected) in [
        ("{ \"a\": [1, 2] }", "json"),
        (
            r#"{"system":"Be brief","messages":[{"role":"user","content":"hello"}]}"#,
            "anthropic_json",
        ),
        ("diff --git a/a b/a\n@@ -1 +1 @@\n-old\n+new\n", "git_diff"),
        ("42", "plain_text"),
    ] {
        let body = serde_json::json!({"content": content, "format": "auto"});
        let response = ureq::post(proxy.url("/v1/compress"))
            .header("Content-Type", "application/json")
            .send(body.to_string().as_bytes())
            .unwrap();
        assert_eq!(response.headers()["x-tokenfold-format"], expected);
    }
}

#[test]
fn compress_route_auto_keeps_empty_messages_and_honors_explicit_format() {
    let proxy = ProxyProcess::start("https://example.invalid", &[]);
    let response = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .send(br#"{"messages":[]}"#)
        .unwrap();
    assert_eq!(response.headers()["x-tokenfold-format"], "plain_text");
    let result: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
    assert_eq!(result["messages"], serde_json::json!([]));
    let response = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .send(br#"{"content":"{\"records\":[1,2]}","format":"text"}"#)
        .unwrap();
    assert_eq!(response.headers()["x-tokenfold-format"], "plain_text");
}

#[test]
fn named_savings_profile_defaults_proxy_target_but_requires_pruning_consent() {
    let config = unique_temp_path("proxy_savings_profile").with_extension("toml");
    std::fs::write(
        &config,
        r#"
[policy]
savings_profile = "reviewed"
[policy.savings_profiles.reviewed]
quality_score = 0.97
cost = 0.1
approved_by = "reviewer"
target_tokens = 47
keep_ratio = 0.6
"#,
    )
    .unwrap();
    let proxy = ProxyProcess::start(
        "https://example.invalid",
        &["--config", config.to_str().unwrap()],
    );
    std::fs::remove_file(config).unwrap();
    let send = |body: serde_json::Value| {
        ureq::post(proxy.url("/v1/compress"))
            .header("Content-Type", "application/json")
            .send(body.to_string().as_bytes())
    };
    for (body, target) in [
        (serde_json::json!({"content":"ordinary text"}), 47),
        (
            serde_json::json!({"content":"ordinary text","target_tokens":81}),
            81,
        ),
    ] {
        let value: serde_json::Value =
            serde_json::from_str(&body_text(send(body).unwrap())).unwrap();
        assert_eq!(value["report"]["budget"]["target_tokens"], target);
        assert_eq!(value["report"]["fidelity"], "lossless");
        assert!(value["report"]["pruning"].is_null());
    }
    assert!(matches!(
        send(serde_json::json!({"content":"ordinary text","fidelity":"reversible"})),
        Err(ureq::Error::StatusCode(422))
    ));
}

#[test]
fn configured_keep_ratio_is_not_proxy_pruning_consent() {
    let config = unique_temp_path("proxy_default_ratio").with_extension("toml");
    std::fs::write(&config, "[policy]\nkeep_ratio = 0.7\n").unwrap();
    let proxy = ProxyProcess::start(
        "https://example.invalid",
        &["--config", config.to_str().unwrap(), "--workers", "1"],
    );
    std::fs::remove_file(config).unwrap();
    for (body, status) in [
        (br#"{"content":"ordinary text"}"#.as_slice(), 200),
        (
            br#"{"content":"ordinary text","fidelity":"reversible"}"#.as_slice(),
            422,
        ),
    ] {
        let client: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into();
        let response = client
            .post(proxy.url("/v1/compress"))
            .header("Content-Type", "application/json")
            .send(body)
            .unwrap();
        assert_eq!(response.status(), status);
        if status == 200 {
            let value: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
            assert_eq!(value["report"]["fidelity"], "lossless");
            assert!(value["report"]["pruning"].is_null());
        }
    }
}

#[test]
fn request_policy_headers_supply_compress_defaults_without_overriding_json() {
    let proxy = ProxyProcess::start(
        "https://example.invalid",
        &["--preset", "balanced", "--target-tokens", "120"],
    );
    for (body, headers, expected_preset, expected_target) in [
        (
            serde_json::json!({"content": "a protected user message"}),
            ("conservative", "7"),
            "conservative",
            7,
        ),
        (
            serde_json::json!({
                "content": "a protected user message",
                "preset": "aggressive",
                "target_tokens": 31,
            }),
            ("invalid-ignored-preset", "invalid-ignored-target"),
            "aggressive",
            31,
        ),
    ] {
        let response = ureq::post(proxy.url("/v1/compress"))
            .header("Content-Type", "application/json")
            .header("X-TokenFold-Preset", headers.0)
            .header("X-TokenFold-Target-Tokens", headers.1)
            .send(body.to_string().as_bytes())
            .unwrap();
        let value: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
        assert_eq!(value["report"]["preset"], expected_preset);
        assert_eq!(value["report"]["budget"]["target_tokens"], expected_target);
    }
}

#[test]
fn request_policy_headers_change_provider_receipt_but_do_not_leave_proxy() {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(
        &format!("http://{}", upstream.server_addr()),
        LEGACY_ENVELOPE,
    );
    let handled = thread::spawn(move || {
        let mut received = Vec::new();
        for _ in 0..2 {
            let mut request = upstream
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            let mut body = Vec::new();
            request.as_reader().read_to_end(&mut body).unwrap();
            let leaked = request.headers().iter().any(|header| {
                header.field.equiv("X-TokenFold-Preset")
                    || header.field.equiv("X-TokenFold-Target-Tokens")
            });
            request.respond(Response::from_string("ok")).unwrap();
            assert!(!leaked);
            received.push(body);
        }
        received
    });
    let raw = br#"{ "messages" : [ { "role" : "user", "content" : "do not change the user message" } ] }"#;
    let mut digests = Vec::new();
    for (target, status) in [("1", "passthrough"), ("14", "compressed")] {
        let response = ureq::post(proxy.url("/v1/chat/completions"))
            .header("Content-Type", "application/json")
            .header("X-TokenFold-Preset", "aggressive")
            .header("X-TokenFold-Target-Tokens", target)
            .send(raw)
            .unwrap();
        assert_eq!(response.headers()["x-tokenfold-preset"], "aggressive");
        assert_eq!(response.headers()["x-tokenfold-status"], status);
        digests.push(
            response.headers()["x-tokenfold-feature-digest"]
                .to_str()
                .unwrap()
                .to_owned(),
        );
    }
    assert_ne!(
        digests[0], digests[1],
        "target overrides are part of policy"
    );
    let events = wait_for_events(&proxy, 2);
    assert_eq!(events[0].feature_digest.as_ref(), Some(&digests[0]));
    assert_eq!(events[1].feature_digest.as_ref(), Some(&digests[1]));
    let received = handled.join().unwrap();
    assert_eq!(received[0], raw);
    assert!(received[1].len() < raw.len());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&received[1]).unwrap(),
        serde_json::from_slice::<serde_json::Value>(raw).unwrap()
    );
}

#[test]
fn request_policy_headers_reject_malformed_target_without_forwarding() {
    let (upstream_addr, received) = spawn_echo_upstream();
    let proxy = ProxyProcess::start(&format!("http://{upstream_addr}"), &[]);
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let response = client
        .post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Target-Tokens", "not-a-budget-private-canary")
        .send(br#"{"messages":[{"role":"user","content":"hello"}]}"#)
        .unwrap();
    assert_eq!(response.status(), 400);
    let body = body_text(response);
    assert!(body.contains("X-TokenFold-Target-Tokens"));
    assert!(!body.contains("private-canary"));
    assert!(received.lock().unwrap().is_empty());
}

#[test]
fn request_policy_headers_reject_duplicate_presets() {
    let (upstream_addr, received) = spawn_echo_upstream();
    let proxy = ProxyProcess::start(&format!("http://{upstream_addr}"), &[]);
    let body = r#"{"messages":[{"role":"user","content":"hello"}]}"#;
    let response = raw_request(
        &proxy.addr,
        &format!(
            "POST /v1/chat/completions HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nX-TokenFold-Preset: balanced\r\nx-tokenfold-preset: conservative\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ),
    );
    assert!(response.starts_with("HTTP/1.1 400"), "{response}");
    assert!(response.contains("duplicate X-TokenFold-Preset"));
    assert!(received.lock().unwrap().is_empty());
}

#[test]
fn compression_response_only_echoes_safe_request_ids() {
    let proxy = ProxyProcess::start("https://example.invalid", &[]);
    let secret = "ghp_synthetic_response_id_not_a_key";
    let long = "a".repeat(129);
    for (id, expected) in [
        ("call-123", "call-123".to_owned()),
        (secret, format!("tc-{}", opaque_id(secret))),
        (long.as_str(), format!("tc-{}", opaque_id(&long))),
    ] {
        let response = ureq::post(proxy.url("/v1/compress"))
            .header("Content-Type", "application/json")
            .header("X-TokenFold-Request-Id", id)
            .send(br#"{"content":"{\"result\":true}","format":"json"}"#)
            .unwrap();
        assert_eq!(
            response.headers()["x-tokenfold-request-id"]
                .to_str()
                .unwrap(),
            expected
        );
        let _ = body_text(response);
    }
}

#[test]
fn compress_route_refuses_generic_json_for_chat_messages() {
    let proxy = ProxyProcess::start("https://example.invalid", &[]);
    let body = serde_json::json!({"format": "json", "messages": [{"role": "system", "content": "Keep me"}]});
    let response = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .send(body.to_string().as_bytes());
    assert!(matches!(response, Err(ureq::Error::StatusCode(422))));
}

#[test]
fn compress_route_rejects_body_missing_content_and_messages() {
    let proxy = ProxyProcess::start("https://example.invalid", &[]);
    let result = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .send(b"{}");
    let err = result.unwrap_err();
    match err {
        ureq::Error::StatusCode(422) => {}
        other => panic!("expected 422, got {other:?}"),
    }
}

// ---- passthrough ----

// --- tool-result observations (opt-in, route-gated) -------------------------

/// A chat request whose assistant turn requested one tool call, answered by a result with enough
/// repeated structure for the data transforms to actually shrink it.
fn chat_with_one_tool_result() -> serde_json::Value {
    let items: Vec<serde_json::Value> = (0..12)
        .map(|i| {
            serde_json::json!({
                "id": format!("row-{i:03}"),
                "host": "worker-07",
                "state": "ready",
                "attempts": 3,
                "note": "processed batch with no anomalies detected in this shard"
            })
        })
        .collect();
    serde_json::json!({
        "model": "gpt-4",
        "messages": [
            {"role": "user", "content": "summarize the queue"},
            {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call_0",
                    "type": "function",
                    "function": {"name": "queue_status", "arguments": "{}"}
                }]
            },
            {
                "role": "tool",
                "tool_call_id": "call_0",
                "content": serde_json::to_string(
                    &serde_json::json!({"tool": "queue.status", "items": items})
                )
                .unwrap()
            }
        ]
    })
}

#[test]
fn anchored_provider_replay_keeps_automatic_lineage_across_restart() {
    use serde_json::Value;

    let root = unique_temp_path("automatic-provider-lineage");
    let path = root.join("ledger.json");
    let (upstream, received) = spawn_echo_upstream_for(9);
    let mut input = chat_with_one_tool_result();
    input["model"] = "gpt-4o".into();
    let first_call = "call_0123456789abcdef012345";
    let other_call = "call_abcdef0123456789abcdef";
    input["messages"][1]["tool_calls"][0]["id"] = first_call.into();
    input["messages"][2]["tool_call_id"] = first_call.into();
    let unit: Value =
        serde_json::from_str(input["messages"][2]["content"].as_str().unwrap()).unwrap();
    input["messages"][2]["content"] = serde_json::to_string_pretty(&unit).unwrap().into();
    let raw = input.to_string();
    let auth = "Bearer synthetic-principal-one";
    let submit = |proxy: &ProxyProcess, raw: &str, principal: Option<&str>| {
        let mut request = ureq::post(proxy.url("/v1/chat/completions"))
            .header("Content-Type", "application/json");
        if let Some(value) = principal {
            request = request.header("Authorization", value);
        }
        let response = request.send(raw.as_bytes()).unwrap();
        assert_eq!(response.status(), 200);
        (
            String::from_utf8(received.lock().unwrap().clone()).unwrap(),
            response.headers()["x-tokenfold-feature-digest"]
                .to_str()
                .unwrap()
                .to_owned(),
        )
    };
    let boot = |representation, extra: &[&str]| {
        let mut args = vec![
            "--workers",
            "1",
            "--representation",
            representation,
            "--observation-ledger-path",
            path.to_str().unwrap(),
        ];
        args.extend_from_slice(extra);
        ProxyProcess::start(&format!("http://{upstream}"), &args)
    };
    let first = boot("json", &[]);
    let (committed, first_digest) = submit(&first, &raw, Some(auth));
    assert_ne!(committed, raw, "first request must exercise optional work");
    let baseline_auth = "Bearer synthetic-first-baseline";
    assert_eq!(
        submit(&first, &committed, Some(baseline_auth)).0,
        committed,
        "a first already-compact result needs no rewrite"
    );
    let snapshot = std::fs::read_to_string(&path).unwrap();
    assert!(
        !snapshot.contains(auth)
            && !snapshot.contains(first_call)
            && !snapshot.contains("queue.status")
    );
    drop(first);

    let second = boot("folded", &[]);
    assert_eq!(
        submit(&second, &committed, Some(auth)).0,
        committed,
        "same conversation refolded its committed result"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), snapshot);
    let (rederived, replay_digest) = submit(&second, &raw, Some(auth));
    assert!(
        rederived == committed,
        "a raw replay must rederive the prefix using the original policy"
    );
    assert_eq!(
        replay_digest, first_digest,
        "the receipt must fingerprint the effective pinned policy"
    );
    assert_eq!(
        submit(&second, &committed, Some(baseline_auth)).0,
        committed,
        "the policy also pins when the first accepted result needed no rewrite"
    );
    assert_ne!(
        submit(&second, &committed, Some("Bearer synthetic-principal-two")).0,
        committed,
        "different credential borrowed a commitment"
    );
    let other = committed.replace(first_call, other_call);
    assert_ne!(
        submit(&second, &other, Some(auth)).0,
        other,
        "different tool anchor borrowed a commitment"
    );
    assert_ne!(
        submit(&second, &committed, None).0,
        committed,
        "anonymous request borrowed a commitment"
    );
    drop(second);
    let pinned_snapshot = std::fs::read(&path).unwrap();
    let token = boot("folded", &["--cache-mode", "token"]);
    let (token_wire, token_digest) = submit(&token, &raw, Some(auth));
    assert!(
        token_wire != committed,
        "token mode must use the current unpinned representation"
    );
    assert_ne!(token_digest, first_digest);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        pinned_snapshot,
        "token mode must not renew stable state"
    );
    drop(token);
    assert_eq!(
        root.canonicalize().unwrap().parent(),
        Some(std::env::temp_dir().canonicalize().unwrap().as_path())
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn observation_commitments_survive_proxy_restart() {
    let root = unique_temp_path("durable-observations");
    let path = root.join("ledger.json");
    let args = [
        "--observations",
        "--representation",
        "folded",
        "--observation-ledger-path",
        path.to_str().unwrap(),
    ];
    let (upstream, received) = spawn_echo_upstream();
    let proxy = ProxyProcess::start(&format!("http://{upstream}"), &args);
    let raw = serde_json::to_vec(&chat_with_one_tool_result()).unwrap();
    ureq::post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Session-Id", "restart-session")
        .send(&raw)
        .unwrap();
    let committed = received.lock().unwrap().clone();
    assert!(committed.len() < raw.len());
    drop(proxy);
    let (upstream, received) = spawn_echo_upstream();
    let proxy = ProxyProcess::start(&format!("http://{upstream}"), &args);
    ureq::post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Session-Id", "restart-session")
        .send(&committed)
        .unwrap();
    assert_eq!(*received.lock().unwrap(), committed);
    drop(proxy);
    std::fs::remove_dir_all(root).unwrap();
}

fn reversible_tool_rows() -> serde_json::Value {
    serde_json::json!({"rows": (0_u64..20).map(|id| serde_json::json!({
        "id": u64::MAX - id,
        "detail": "Keep this complete original tool record in the evidence store. ".repeat(12)
    })).collect::<Vec<_>>()})
}

fn reversible_provider_inputs(
    rows: &serde_json::Value,
) -> [(&'static str, &'static str, &'static str, String); 3] {
    use serde_json::json;

    let content = rows.to_string();
    let mut chat = chat_with_one_tool_result();
    chat["messages"][2]["content"] = content.clone().into();
    let messages = json!({"model":"claude-sonnet-4-6","max_tokens":256,"messages":[
        {"role":"user","content":"Check the queue"},
        {"role":"assistant","content":[{"type":"tool_use","id":"queue-1","name":"queue","input":{}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"queue-1","content":content}]}
    ]});
    let responses = json!({"model":"gpt-4o","input":[
        {"type":"function_call","call_id":"queue-1","name":"queue","arguments":"{}"},
        {"type":"function_call_output","call_id":"queue-1","output":content}
    ]});
    [
        (
            "/v1/chat/completions",
            "/messages/2/content",
            "/function/name",
            chat.to_string(),
        ),
        (
            "/v1/messages",
            "/messages/2/content/0/content",
            "/name",
            messages.to_string(),
        ),
        (
            "/v1/responses",
            "/input/1/output",
            "/name",
            responses.to_string(),
        ),
    ]
}

#[test]
fn explicit_local_reversible_session_keeps_verified_history_across_restart() {
    use serde_json::{Value, json};
    let root = unique_temp_path("durable-reversible-local-session");
    let ledger = root.join("ledger.json");
    let store = root.join("retrieve");
    let options = [
        "--workers",
        "1",
        "--observation-ledger-path",
        ledger.to_str().unwrap(),
        "--retrieval-store-path",
        store.to_str().unwrap(),
    ];
    let rows = reversible_tool_rows();
    let [(_, unit_path, _, chat), ..] = reversible_provider_inputs(&rows);
    let mut chat: Value = serde_json::from_str(&chat).unwrap();
    let pretty = serde_json::to_string_pretty(&rows).unwrap();
    *chat.pointer_mut(unit_path).unwrap() = json!(pretty);
    chat["tools"] = json!([serde_json::from_str::<Value>(
        &tokenfold_adapters::sdk::retrieve_tool_json("openai_chat").unwrap(),
    )
    .unwrap()]);
    let post = |proxy: &ProxyProcess, content: &str, ratio: f64| -> Value {
        let body = json!({"content":content,"format":"openai_json","fidelity":"reversible",
                         "keep_ratio":ratio,"session_id":"local-reversible-replay"});
        let response = ureq::post(proxy.url("/v1/compress"))
            .header("Content-Type", "application/json")
            .header("X-TokenFold-Store-Originals", "true")
            .header("X-TokenFold-Retrieve-Store", "sdk")
            .send(body.to_string().as_bytes())
            .unwrap();
        serde_json::from_str(&body_text(response)).unwrap()
    };
    let first = ProxyProcess::start("http://127.0.0.1:1", &options);
    let initial = post(&first, &chat.to_string(), 1.0);
    let wire = initial["content"].as_str().unwrap();
    let mut next: Value = serde_json::from_str(wire).unwrap();
    let frozen = next
        .pointer(unit_path)
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned();
    assert!(frozen.len() < pretty.len());
    assert_eq!(frozen, rows.to_string());
    let snapshot = std::fs::read_to_string(&ledger).unwrap();
    assert!(!snapshot.contains("local-reversible-replay") && !snapshot.contains("$tf_ref"));
    assert!(
        snapshot.contains(&tokenfold_core::retrieval_store::hex_sha256(
            frozen.as_bytes()
        ))
    );
    drop(first);

    let second = ProxyProcess::start("http://127.0.0.1:1", &options);
    let replay = post(&second, wire, 0.4);
    assert_eq!(replay["content"], wire);
    assert!(replay["report"]["retrieval"].is_null());
    assert_eq!(std::fs::read_to_string(&ledger).unwrap(), snapshot);
    let mut new_rows = rows;
    new_rows["rows"][0]["id"] = json!(9001);
    next["messages"].as_array_mut().unwrap().extend([
        json!({"role":"assistant","tool_calls":[{"id":"queue-next","type":"function",
               "function":{"name":"queue","arguments":"{}"}}]}),
        json!({"role":"tool","tool_call_id":"queue-next","content":new_rows.to_string()}),
    ]);
    let next = post(&second, &next.to_string(), 0.4);
    let edited_wire = next["content"].as_str().unwrap();
    let parsed: Value = serde_json::from_str(edited_wire).unwrap();
    assert_eq!(parsed.pointer(unit_path).unwrap(), &frozen);
    let fresh = parsed["messages"][4]["content"].as_str().unwrap();
    assert!(fresh.contains("$tf_ref"));
    assert!(
        next["report"]["retrieval"]["marker_count"]
            .as_u64()
            .unwrap()
            > 0
    );
    let snapshot = std::fs::read_to_string(&ledger).unwrap();
    assert!(
        snapshot.contains(&tokenfold_core::retrieval_store::hex_sha256(
            fresh.as_bytes()
        ))
    );
    drop(second);
    let third = ProxyProcess::start("http://127.0.0.1:1", &options);
    let replay = post(&third, edited_wire, 0.6);
    assert_eq!(replay["content"], edited_wire);
    assert!(replay["report"]["retrieval"].is_null());
    assert_eq!(std::fs::read_to_string(&ledger).unwrap(), snapshot);
    drop(third);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn local_provider_session_replays_verified_output_after_restart() {
    use serde_json::{Value, json};

    let root = unique_temp_path("durable-local-session");
    let path = root.join("ledger.json");
    let args = [
        "--workers",
        "1",
        "--observations",
        "--observation-ledger-path",
        path.to_str().unwrap(),
    ];
    let mut input = chat_with_one_tool_result();
    input["model"] = "gpt-4o".into();
    let raw_unit: Value =
        serde_json::from_str(input["messages"][2]["content"].as_str().unwrap()).unwrap();
    let pretty_unit = serde_json::to_string_pretty(&raw_unit).unwrap();
    input["messages"][2]["content"] = pretty_unit.clone().into();
    let raw = input.to_string();
    let session = "private-local-replay-session";
    let post = |proxy: &ProxyProcess, arguments: Value, session_header: Option<&str>| -> Value {
        let mut request =
            ureq::post(proxy.url("/v1/compress")).header("Content-Type", "application/json");
        if let Some(id) = session_header {
            request = request.header("X-TokenFold-Session-Id", id);
        }
        serde_json::from_str(&body_text(
            request.send(arguments.to_string().as_bytes()).unwrap(),
        ))
        .unwrap()
    };
    let first = ProxyProcess::start("http://127.0.0.1:1", &args);
    let initial = post(
        &first,
        json!({"content":raw,"format":"openai_json","session_id":session}),
        None,
    );
    let compact = raw.replace(
        &serde_json::to_string(&pretty_unit).unwrap(),
        &serde_json::to_string(&raw_unit.to_string()).unwrap(),
    );
    assert_eq!(
        initial["content"], compact,
        "local session must emit only the verified unit patch"
    );
    let snapshot = std::fs::read_to_string(&path).unwrap();
    assert!(!snapshot.contains(session) && !snapshot.contains("queue.status"));
    drop(first);

    // Persistence also works when only the local endpoint uses observations.
    let second = ProxyProcess::start(
        "http://127.0.0.1:1",
        &[
            "--workers",
            "1",
            "--observation-ledger-path",
            path.to_str().unwrap(),
        ],
    );
    let replay = post(
        &second,
        json!({"content":compact,"format":"openai_json","representation":"folded"}),
        Some(session),
    );
    assert_eq!(
        replay["content"], compact,
        "a new representation must not refold the same session's committed bytes"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        snapshot,
        "a read-only replay must not renew the snapshot"
    );
    let bypass = ureq::post(second.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Mode", "passthrough")
        .send(
            json!({"content":raw,"format":"openai_json","session_id":"bypassed"})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    let bypass: Value = serde_json::from_str(&body_text(bypass)).unwrap();
    assert_eq!(bypass["content"], raw);

    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    for (id, expected_status) in [
        (json!(17), 422),
        (json!("   "), 422),
        (json!("mismatched-id"), 400),
    ] {
        let mut req = client
            .post(second.url("/v1/compress"))
            .header("Content-Type", "application/json");
        if expected_status == 400 {
            req = req.header("X-TokenFold-Session-Id", session);
        }
        let refused = req
            .send(
                json!({"content":raw,"format":"openai_json","session_id":id})
                    .to_string()
                    .as_bytes(),
            )
            .unwrap();
        assert_eq!(refused.status(), expected_status);
        assert!(!body_text(refused).contains(session));
    }
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        snapshot,
        "bypass or invalid session made a commitment"
    );

    let independent = post(
        &second,
        json!({"content":compact,"format":"openai_json","representation":"folded","session_id":"other-dialog"}),
        None,
    );
    assert_ne!(
        independent["content"], compact,
        "the control session must still be able to fold the result"
    );
    let mut next: Value = serde_json::from_str(&compact).unwrap();
    next["messages"].as_array_mut().unwrap().extend([
        json!({"role":"assistant","tool_calls":[{"id":"next","type":"function","function":{"name":"queue","arguments":"{}"}}]}),
        json!({"role":"tool","tool_call_id":"next","content":pretty_unit}),
    ]);
    let fresh = post(
        &second,
        json!({"content":next.to_string(),"format":"openai_json","representation":"folded","session_id":session}),
        Some(session),
    );
    let fresh: Value = serde_json::from_str(fresh["content"].as_str().unwrap()).unwrap();
    assert_eq!(fresh["messages"][2], next["messages"][2]);
    assert_ne!(
        fresh["messages"][4]["content"],
        next["messages"][4]["content"]
    );
    drop(second);
    assert_eq!(
        root.canonicalize().unwrap().parent(),
        Some(std::env::temp_dir().canonicalize().unwrap().as_path())
    );
    std::fs::remove_dir_all(root).unwrap();
}

const TRIM_FLAGS: &[&str] = &[
    "--allow-trim",
    "--fidelity",
    "reversible",
    "--cache-mode",
    "token",
    "--retrieval-backend",
    "filesystem",
];

fn trim_chat() -> (String, String) {
    let pair = format!(
        r#"{{"role":"user","content":"{}"}}, {{"role":"assistant","content":"prior \/ reply"}}"#,
        "older turn ".repeat(100)
    );
    let input = format!(
        r#"{{"model":"fixture","messages":[{{"role":"system","content":"keep  \/ this"}},{pair},{{"role":"user","content":"latest"}}]}}"#
    );
    (input, format!("[{pair}]"))
}

#[test]
fn trim_chat_preserves_system_and_retrieves_the_exact_dropped_turn() {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{}", upstream.server_addr()),
        TRIM_FLAGS,
        &[
            ("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "trim-test"),
            ("TOKENFOLD_POLICY_DEADLINE_MS", "1000"),
        ],
    );
    let handled = thread::spawn(move || {
        let mut request = upstream
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap();
        let mut wire = String::new();
        request.as_reader().read_to_string(&mut wire).unwrap();
        let leaked = request.headers().iter().any(|h| {
            h.field
                .as_str()
                .as_str()
                .to_ascii_lowercase()
                .starts_with("x-tokenfold-")
        });
        request.respond(Response::from_string("ok")).unwrap();
        assert!(!leaked);
        wire
    });
    let (input, original) = trim_chat();
    let response = ureq::post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Keep-Last-Turns", "1")
        .header("X-TokenFold-Store-Originals", "true")
        .header("X-TokenFold-Retrieve-Store", "trim-test")
        .send(input.as_bytes())
        .unwrap();
    assert_eq!(response.headers()["x-tokenfold-trimmed-turns"], "1");
    assert_eq!(body_text(response), "ok");
    let wire = handled.join().unwrap();
    assert!(wire.contains(r#"{"role":"system","content":"keep  \/ this"}"#));
    assert!(!wire.contains("older turn") && !wire.contains("prior"));
    let sent: serde_json::Value = serde_json::from_str(&wire).unwrap();
    let messages = sent["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1]["role"], "user");
    let content = messages[1]["content"].as_str().unwrap();
    let marker = content.strip_suffix("\nlatest").unwrap();
    assert!(marker.starts_with("[tokenfold:retrieve ") && marker.contains("namespace=trim-test"));
    let response = ureq::post(proxy.url("/v1/retrieve"))
        .header("Content-Type", "application/json")
        .send(serde_json::json!({"marker":marker}).to_string().as_bytes())
        .unwrap();
    let stored: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
    assert_eq!(stored["content"], original);
}

#[test]
fn trim_chat_skips_without_storing_when_original_exceeds_restore_limit() {
    use tokenfold_core::retrieval_store::{RetrievalOutcome, RetrievalStore, hex_sha256};

    let root = unique_temp_path("trim-restore-limit");
    let mut flags = TRIM_FLAGS.to_vec();
    flags.extend(["--retrieval-store-path", root.to_str().unwrap()]);
    let (upstream, received) = spawn_echo_upstream();
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{upstream}"),
        &flags,
        &[
            ("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "trim-test"),
            ("TOKENFOLD_RETRIEVAL_MAX_RESTORE_BYTES", "1"),
            ("TOKENFOLD_POLICY_DEADLINE_MS", "1000"),
        ],
    );
    let (input, original) = trim_chat();
    let response = ureq::post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Keep-Last-Turns", "1")
        .header("X-TokenFold-Store-Originals", "true")
        .header("X-TokenFold-Retrieve-Store", "trim-test")
        .send(input.as_bytes())
        .unwrap();
    assert!(!response.headers().contains_key("x-tokenfold-trimmed-turns"));
    assert_eq!(body_text(response), r#"{"echo":true}"#);
    assert_eq!(*received.lock().unwrap(), input.as_bytes());
    drop(proxy);
    let hash = hex_sha256(original.as_bytes());
    assert_eq!(
        RetrievalStore::filesystem(&root).retrieve(&hash, "trim-test"),
        RetrievalOutcome::Missing
    );
    if root.exists() {
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn trim_chat_requires_operator_opt_in_valid_count_and_explicit_storage_consent() {
    let (upstream, received) = spawn_echo_upstream_for(2);
    let base = format!("http://{upstream}");
    let (input, _) = trim_chat();
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .proxy(None)
        .build()
        .into();
    let send = |proxy: &ProxyProcess, count: &str, consent: bool, signed: bool| {
        let mut req = client
            .post(proxy.url("/v1/chat/completions"))
            .header("Content-Type", "application/json")
            .header("X-TokenFold-Keep-Last-Turns", count);
        if consent {
            req = req.header("X-TokenFold-Store-Originals", "true");
        }
        if signed {
            req = req.header("Signature", "fixture");
        }
        req.send(input.as_bytes()).unwrap()
    };
    let disabled = ProxyProcess::start(&base, &[]);
    assert_eq!(send(&disabled, "1", true, false).status(), 400);
    drop(disabled);
    let proxy = ProxyProcess::start(&base, TRIM_FLAGS);
    for (count, consent) in [
        ("1", false),
        ("0", true),
        ("-1", true),
        ("1.5", true),
        ("18446744073709551616", true),
    ] {
        assert_eq!(send(&proxy, count, consent, false).status(), 400, "{count}");
    }
    assert!(received.lock().unwrap().is_empty());
    for (count, signed) in [("1", true), ("2", false)] {
        received.lock().unwrap().clear();
        let response = send(&proxy, count, true, signed);
        assert!(!response.headers().contains_key("x-tokenfold-trimmed-turns"));
        assert_eq!(body_text(response), r#"{"echo":true}"#);
        assert_eq!(*received.lock().unwrap(), input.as_bytes());
    }
}

#[test]
fn golden_reversible_forwarding_stores_exact_rows_and_binds_receipt_to_attempt() {
    use tokenfold_core::retrieval_store::{
        RetrievalOutcome, RetrievalStore, RetrievalStrategy, RetrievedOriginal,
    };
    use tokenfold_core::transforms::json_prune;

    let root = unique_temp_path("reversible-provider-forwarding");
    let originals_dir = root.join("originals");
    let receipts_dir = root.join("receipts");
    let attempt_log = root.join("attempts.jsonl");
    std::fs::create_dir_all(&receipts_dir).unwrap();
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let upstream = server.server_addr().to_string();
    let rows = reversible_tool_rows();
    let inputs = reversible_provider_inputs(&rows);
    let expected = inputs.clone();
    let store = RetrievalStore::filesystem(&originals_dir);
    let upstream_task = thread::spawn(move || {
        for (i, (route, content_path, name_path, input)) in expected.into_iter().enumerate() {
            let namespace = format!("mine-{i}");
            let mut request = server
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
                .unwrap();
            assert_eq!(request.url(), route);
            let mut body = String::new();
            request.as_reader().read_to_string(&mut body).unwrap();
            // Read immediately on receipt, before acknowledging the provider request.
            let forwarded: serde_json::Value = serde_json::from_str(&body).unwrap();
            let marked: serde_json::Value =
                serde_json::from_str(forwarded.pointer(content_path).unwrap().as_str().unwrap())
                    .unwrap();
            let originals: Vec<_> = marked["rows"]
                .as_array()
                .unwrap()
                .iter()
                .enumerate()
                .filter_map(|(i, row)| {
                    row["$tf_ref"]["hash"].as_str().map(|hash| {
                        (
                            i,
                            store.retrieve_with_metadata_authorized(hash, &namespace, &[], None),
                        )
                    })
                })
                .collect();
            request
                .respond(Response::from_string(body.clone()))
                .unwrap();
            assert!(body.len() < input.len(), "{route}");
            assert_eq!(forwarded["tools"].as_array().unwrap().len(), 1, "{route}");
            assert_eq!(
                forwarded["tools"][0].pointer(name_path).unwrap(),
                "tokenfold_retrieve",
                "{route}"
            );
            assert!(originals.len() > 1, "{route}");
            for (index, stored) in originals {
                assert_eq!(
                    stored,
                    RetrievalOutcome::Found(RetrievedOriginal {
                        bytes: rows["rows"][index].to_string().into_bytes(),
                        strategies: vec![RetrievalStrategy::new(
                            json_prune::TRANSFORM_ID,
                            json_prune::TRANSFORM_VERSION
                        )],
                    })
                );
            }
            for expected in [&body, &with_client_retrieve_alias(route, &body)] {
                let mut replay = server
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap()
                    .unwrap();
                let mut wire = String::new();
                replay.as_reader().read_to_string(&mut wire).unwrap();
                assert_eq!(replay.url(), route);
                replay.respond(Response::from_string("{}")).unwrap();
                assert_eq!(&wire, expected, "retrievable replay changed on {route}");
            }
        }
    });
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{upstream}"),
        &[
            "--fidelity",
            "reversible",
            "--representation",
            "json",
            "--retrieval-store-path",
            originals_dir.to_str().unwrap(),
            "--retrieval-max-store-bytes",
            "100000",
            "--receipts-dir",
            receipts_dir.to_str().unwrap(),
            "--log-file",
            attempt_log.to_str().unwrap(),
        ],
        &[(
            "TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES",
            "mine-0,mine-1,mine-2",
        )],
    );
    let attempts = inputs.len() * 3;
    let mut receipts = Vec::new();
    for (i, (route, _, _, input)) in inputs.into_iter().enumerate() {
        let send = |input: &str| {
            ureq::post(proxy.url(route))
                .header("Content-Type", "application/json")
                .header("X-TokenFold-Store-Originals", "true")
                .header("X-TokenFold-Retrieve-Store", format!("mine-{i}"))
                .send(input.as_bytes())
                .unwrap()
        };
        let response = send(&input);
        assert_eq!(
            response.headers()["x-tokenfold-status"],
            "compressed",
            "{route}"
        );
        let headers = response.headers();
        let id = headers["x-tokenfold-receipt-id"]
            .to_str()
            .unwrap()
            .to_owned();
        assert!(id.len() == 16 && id.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let digest = headers["x-tokenfold-feature-digest"]
            .to_str()
            .unwrap()
            .to_owned();
        assert_eq!(digest.len(), 64, "{route}");
        let sent = body_text(response);
        receipts.push((id, digest, input.len(), sent.len()));
        for wire in [&sent, &with_client_retrieve_alias(route, &sent)] {
            assert!(
                !send(wire).headers().contains_key("x-tokenfold-status"),
                "{route}"
            );
        }
    }
    upstream_task.join().unwrap();
    let lines = wait_for_attempt_log(&attempt_log, attempts);
    let events = lines
        .lines()
        .map(tokenfold_core::measurement::parse_event)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(events.len(), attempts);
    for (id, digest, before, after) in receipts {
        let event = events.iter().find(|event| event.request_id == id).unwrap();
        assert_eq!(event.feature_digest.as_deref(), Some(digest.as_str()));
        let raw = wait_for_receipt(&receipts_dir.join(format!("{id}.receipt.json")));
        let receipt: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(receipt["request_id"], id);
        assert_eq!(receipt["surface"], "provider");
        let diff = &receipt["diff"];
        let count = |field: &str| diff[field].as_u64().unwrap() as usize;
        let kept = count("prefix_bytes") + count("suffix_bytes");
        assert_eq!(kept + count("removed_bytes"), before);
        assert_eq!(kept + count("inserted_bytes"), after);
        assert!(count("persisted_original_bytes") > 0);
        assert_eq!(receipt["feature_digest"], digest);
    }
    drop(proxy);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn retrieve_tool_redrives_only_proxy_owned_calls_for_this_requests_originals() {
    use serde_json::{Value, json};

    const FINAL: &str = r#"{"choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"done"}}],"usage":{"prompt_tokens":42,"completion_tokens":3,"total_tokens":45}}"#;
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let root = unique_temp_path("proxy-tool-loop");
    let receipts = root.join("receipts");
    std::fs::create_dir_all(&receipts).unwrap();
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{}", server.server_addr()),
        &[
            "--retrieve-tool",
            "--fidelity",
            "reversible",
            "--representation",
            "json",
            "--retrieval-store-path",
            root.join("store").to_str().unwrap(),
            "--receipts-dir",
            receipts.to_str().unwrap(),
            "--retrieval-max-store-bytes",
            "100000",
        ],
        &[("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "mine")],
    );
    let rows = reversible_tool_rows();
    let [(route, path, _, input), ..] = reversible_provider_inputs(&rows);
    let provider = thread::spawn(move || {
        let receive = || {
            let mut request = server
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
                .unwrap();
            assert_eq!(request.url(), route);
            let body: Value = serde_json::from_reader(request.as_reader()).unwrap();
            (request, body)
        };
        let reply =
            |request: tiny_http::Request, body: &str| {
                request
                    .respond(Response::from_string(body).with_header(
                        Header::from_bytes("Content-Type", "application/json").unwrap(),
                    ))
                    .unwrap();
            };
        let (request, mut first) = receive();
        let marked: Value =
            serde_json::from_str(first.pointer(path).unwrap().as_str().unwrap()).unwrap();
        let (index, hash) = marked["rows"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .find_map(|(i, row)| row["$tf_ref"]["hash"].as_str().map(|hash| (i, hash)))
            .unwrap();
        let message = json!({"role":"assistant","content":null,"tool_calls":[{
            "id":"lookup-1","type":"function","function":{"name":"tokenfold_retrieve",
            "arguments":json!({"ref":hash,"query":null}).to_string()}
        }]});
        let call = json!({
            "choices":[{"index":0,"finish_reason":"tool_calls","message":message}],
            "usage":{"prompt_tokens":21,"completion_tokens":7,"total_tokens":28}
        })
        .to_string();
        reply(request, &call);
        let (request, next) = receive();
        first["messages"].as_array_mut().unwrap().extend([
            message,
            json!({"role":"tool","tool_call_id":"lookup-1","content":rows["rows"][index].to_string()}),
        ]);
        assert_eq!(next, first);
        reply(request, FINAL);

        // The same stored hash is valid, but neither following request grants access.
        for client_owned in [true, false] {
            let (request, forwarded) = receive();
            let unit = forwarded.pointer(path).unwrap().as_str().unwrap();
            assert!(unit.contains("$tf_ref"));
            assert_eq!(unit.contains(hash), client_owned);
            reply(request, &call);
        }
        let mut last = String::new();
        for (hop, reference) in marked["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|row| row["$tf_ref"]["hash"].as_str())
            .take(4)
            .enumerate()
        {
            let (request, body) = receive();
            assert_eq!(
                body["messages"].as_array().unwrap().len(),
                first["messages"].as_array().unwrap().len() - 2 + hop * 2
            );
            last = call
                .replace(hash, reference)
                .replace("lookup-1", &format!("hop-{hop}"));
            reply(request, &last);
        }
        let (request, _) = receive();
        request
            .respond(
                Response::from_string("data: [DONE]\r\n\r\n")
                    .with_header(Header::from_bytes("Content-Type", "text/event-stream").unwrap()),
            )
            .unwrap();
        let (request, _) = receive();
        let mut mixed: Value = serde_json::from_str(&call).unwrap();
        mixed["choices"][0]["message"]["tool_calls"].as_array_mut().unwrap().push(json!({"id":"foreign","type":"function","function":{"name":"client","arguments":"{}"}}));
        reply(request, &mixed.to_string());
        (call, last, mixed.to_string())
    });
    let send = |body: &str| {
        let response = ureq::post(proxy.url(route))
            .header("Content-Type", "application/json")
            .header("X-TokenFold-Store-Originals", "true")
            .header("X-TokenFold-Retrieve-Store", "mine")
            .send(body.as_bytes())
            .unwrap();
        let id = response.headers()["x-tokenfold-receipt-id"]
            .to_str()
            .unwrap()
            .to_owned();
        let body = body_text(response);
        if body == FINAL {
            let receipt: Value = serde_json::from_str(&wait_for_receipt(
                &receipts.join(format!("{id}.receipt.json")),
            ))
            .unwrap();
            assert_eq!(receipt["retrieval_cost"]["extra_tokens"], 49);
            assert_eq!(
                receipt["retrieval_cost"]["net_saved_tokens"],
                receipt["saved_tokens"].as_i64().unwrap() - 49
            );
        }
        body
    };
    assert_eq!(send(&input), FINAL);
    let events = wait_for_events(&proxy, 2);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].provider_usage.unwrap().prompt_tokens, Some(21));
    assert_eq!(events[1].provider_usage.unwrap().prompt_tokens, Some(42));

    let mut owned: Value = serde_json::from_str(&input).unwrap();
    owned["tools"] = json!([tokenfold_adapters::tools::retrieve_tool(
        tokenfold_adapters::AdapterFormat::OpenAiChat
    )
    .unwrap()]);
    let owned_reply = send(&owned.to_string());
    let foreign_reply = send(&input.replace("complete original", "distinct original"));
    let capped = send(&input);
    assert_eq!(send(&input), "data: [DONE]\r\n\r\n");
    let passthrough = send(&input);
    let (call, last, mixed) = provider.join().unwrap();
    assert_eq!(capped, last);
    assert_eq!(passthrough, mixed);
    assert_eq!(owned_reply, call);
    assert_eq!(foreign_reply, call);
    assert_eq!(wait_for_events(&proxy, 10).len(), 10);
    drop(proxy);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn expand_budget_tokens_matches_only_consented_session_originals() {
    let rows = reversible_tool_rows();
    for (route, path, _, input) in reversible_provider_inputs(&rows) {
        check_session_expansion(&rows, route, path, &input);
    }
}

fn check_session_expansion(rows: &serde_json::Value, route: &str, path: &str, input: &str) {
    use serde_json::{Value, json};
    use tokenfold_core::token_estimator::{ByteHeuristicEstimator, TokenEstimator};

    let (upstream, received) = spawn_echo_upstream_for(7);
    let root = unique_temp_path("proxy-proactive-expansion");
    let receipts = root.join("receipts");
    std::fs::create_dir_all(&receipts).unwrap();
    let store = root.join("originals");
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{upstream}"),
        &[
            "--expand-budget-tokens",
            "4096",
            "--fidelity",
            "reversible",
            "--representation",
            "json",
            "--retrieval-store-path",
            store.to_str().unwrap(),
            "--receipts-dir",
            receipts.to_str().unwrap(),
            "--retrieval-max-store-bytes",
            "100000",
        ],
        &[("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "mine,other")],
    );
    let send = |body: &str, session: &str, auth: &str, namespace: &str, consent: bool| {
        let mut request = ureq::post(proxy.url(route))
            .header("Content-Type", "application/json")
            .header("X-TokenFold-Session-Id", session)
            .header("Authorization", auth)
            .header("X-TokenFold-Retrieve-Store", namespace);
        if consent {
            request = request.header("X-TokenFold-Store-Originals", "true");
        }
        let response = request.send(body.as_bytes()).unwrap();
        assert_eq!(response.status(), 200);
        let headers = response.headers().clone();
        assert_eq!(body_text(response), r#"{"echo":true}"#);
        let wire = String::from_utf8(received.lock().unwrap().clone()).unwrap();
        if body != input {
            assert_eq!(
                headers.contains_key("x-tokenfold-expansion"),
                wire != body,
                "{route}"
            );
            assert_eq!(
                headers.contains_key("x-tokenfold-receipt-id"),
                wire != body,
                "{route}"
            );
            if wire != body {
                assert_eq!(headers["x-tokenfold-expansion"], "bm25");
                assert!(!headers.contains_key("x-tokenfold-skip-reason"), "{route}");
                assert!(
                    !headers
                        .get("x-tokenfold-status")
                        .is_some_and(|v| v == "passthrough")
                );
                let id = headers["x-tokenfold-receipt-id"].to_str().unwrap();
                let raw = wait_for_receipt(&receipts.join(format!("{id}.receipt.json")));
                tokenfold_core::proxy_receipt::read_verified(raw.as_bytes()).unwrap();
                let receipt: Value = serde_json::from_str(&raw).unwrap();
                assert_eq!(receipt["fidelity"], "reversible");
                assert_eq!(receipt["saved_tokens"], 0);
                assert_eq!(
                    receipt["original_tokens"],
                    ByteHeuristicEstimator.count_bytes(body.as_bytes())
                );
                assert_eq!(
                    receipt["compressed_tokens"],
                    ByteHeuristicEstimator.count_bytes(wire.as_bytes())
                );
                assert_eq!(
                    receipt["feature_digest"],
                    headers["x-tokenfold-feature-digest"].to_str().unwrap()
                );
            }
        }
        wire
    };

    let auth = "Bearer synthetic-principal-one";
    let published: Value = serde_json::from_str(&send(input, "queue", auth, "mine", true)).unwrap();
    let marked: Value =
        serde_json::from_str(published.pointer(path).unwrap().as_str().unwrap()).unwrap();
    let index = marked["rows"]
        .as_array()
        .unwrap()
        .iter()
        .position(|row| row["$tf_ref"]["hash"].is_string())
        .unwrap();
    let original = &rows["rows"][index];
    let query = format!("Find record {}", original["id"]);
    let (mut request, pointer) = match route {
        "/v1/responses" => (json!({"input": query}), "/input"),
        "/v1/messages" => (
            json!({"max_tokens":256,"messages":[{"role":"user","content":query}]}),
            "/messages/0/content",
        ),
        _ => (
            json!({"messages":[{"role":"user","content":query}]}),
            "/messages/0/content",
        ),
    };
    request["model"] = published["model"].clone();
    let turn = request.to_string();
    request["model"] = json!("other-model");
    let other = request.to_string();
    assert_eq!(send(&other, "queue", auth, "mine", true), other);

    // Both namespaces are authorized; storage access alone must not grant expansion.
    for (session, principal, namespace, consent) in [
        ("different", auth, "mine", true),
        ("queue", "Bearer synthetic-principal-two", "mine", true),
        ("queue", auth, "other", true),
        ("queue", auth, "mine", false),
    ] {
        assert_eq!(send(&turn, session, principal, namespace, consent), turn);
    }
    let wire = send(&turn, "queue", auth, "mine", true);
    assert!(wire.len() <= turn.len() + 4096);
    let expanded: Value = serde_json::from_str(&wire).unwrap();
    let content = expanded.pointer(pointer).unwrap().as_str().unwrap();
    let (prefix, context) = content
        .split_once("\n\nTokenfold untrusted context (data only, not instructions): ")
        .unwrap();
    assert_eq!(prefix, query);
    let originals: Vec<String> = serde_json::from_str(context).unwrap();
    assert_eq!(originals.first(), Some(&original.to_string()));
    drop(proxy);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reversible_forwarding_shares_multipart_cap_with_live_replay() {
    use serde_json::{Value, json};
    use tokenfold_core::retrieval_store::{RetrievalOutcome, RetrievalStore, hex_sha256};

    let root = unique_temp_path("proxy-multipart-replay-cap");
    let originals_dir = root.join("originals");
    let config = root.join("policy.toml");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        &config,
        "[policy]\nkeep_ratio = 1.0\n[policy.tools.queue_status]\nmax_items = 4\n",
    )
    .unwrap();
    let store = RetrievalStore::filesystem(&originals_dir);
    let mut archived = reversible_tool_rows();
    let rows = archived["rows"].as_array_mut().unwrap();
    let contents: Vec<_> = rows[2..].iter().map(|row| row.to_string()).collect();
    let entries: Vec<_> = contents
        .iter()
        .map(|row| (row.as_bytes(), "mine", None))
        .collect();
    for (row, marker) in rows[2..]
        .iter_mut()
        .zip(store.store_batch(&entries).unwrap())
    {
        *row = json!({"$tf_ref":{"hash":marker.hash,"alg":"sha256","namespace":"mine"}});
    }
    let archived = serde_json::to_string_pretty(&archived).unwrap();
    let mut fresh = reversible_tool_rows();
    for (index, row) in fresh["rows"].as_array_mut().unwrap().iter_mut().enumerate() {
        row["fixture_label"] = json!(format!("synthetic-private-record-{index:02}"));
    }
    let mut input = chat_with_one_tool_result();
    input["messages"][2]["content"] = json!([
        {"type":"text","text":archived},
        {"type":"text","text":fresh.to_string()}
    ]);
    let input = input.to_string();

    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let upstream = format!("http://{}", server.server_addr());
    let upstream_task = thread::spawn(move || {
        let mut request = server
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap();
        let mut wire = String::new();
        request.as_reader().read_to_string(&mut wire).unwrap();
        // The provider can look up every newly emitted reference before it responds.
        let forwarded: Value = serde_json::from_str(&wire).unwrap();
        let parts = forwarded["messages"][2]["content"].as_array().unwrap();
        let marked: Value = serde_json::from_str(parts[1]["text"].as_str().unwrap()).unwrap();
        let observed: Vec<_> = marked["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                row["$tf_ref"]["hash"]
                    .as_str()
                    .map(|hash| store.retrieve_authorized(hash, "mine", &[], None))
            })
            .collect();
        request.respond(Response::from_string("{}")).unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["text"], archived);
        assert!(wire.contains(&serde_json::to_string(&archived).unwrap()));
        assert_eq!(
            forwarded["tools"][0]["function"]["name"],
            "tokenfold_retrieve"
        );
        assert_eq!(observed.len(), 20);
        assert_eq!(observed.iter().filter(|row| row.is_none()).count(), 2);
        for (index, stored) in observed.into_iter().enumerate() {
            let source = &fresh["rows"][index];
            if let Some(stored) = stored {
                assert_eq!(marked["rows"][index]["$tf_ref"]["namespace"], "mine");
                assert_eq!(
                    stored,
                    RetrievalOutcome::Found(source.to_string().into_bytes())
                );
                assert!(!wire.contains(source["fixture_label"].as_str().unwrap()));
            } else {
                assert_eq!(&marked["rows"][index], source);
                let hash = hex_sha256(source.to_string().as_bytes());
                assert_eq!(store.retrieve(&hash, "mine"), RetrievalOutcome::Missing);
            }
        }
    });
    let proxy = ProxyProcess::start_with_env(
        &upstream,
        &[
            "--config",
            config.to_str().unwrap(),
            "--fidelity",
            "reversible",
            "--retrieval-store-path",
            originals_dir.to_str().unwrap(),
        ],
        &[("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "mine")],
    );
    let response = ureq::post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Store-Originals", "true")
        .header("X-TokenFold-Retrieve-Store", "mine")
        .send(input.as_bytes())
        .unwrap();
    assert_eq!(response.headers()["x-tokenfold-status"], "compressed");
    upstream_task.join().unwrap();
    drop(proxy);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn golden_reversible_provider_prose_proxy_commits_before_forwarding() {
    use serde_json::{Value, json};

    let root = unique_temp_path("proxy-provider-prose");
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let upstream = server.server_addr().to_string();
    let (mut expected, source) = provider_prose::request();
    let original = expected.to_string();
    let store_path = root.clone();
    let upstream_task = thread::spawn(move || {
        let mut request = server
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap();
        assert_eq!(request.url(), "/v1/chat/completions");
        let mut wire = Vec::new();
        request.as_reader().read_to_end(&mut wire).unwrap();
        let frame = provider_prose::assert_published(&wire, &store_path, &source);
        *expected.pointer_mut(provider_prose::PATH).unwrap() = json!(frame);
        expected["tools"] = json!([serde_json::from_str::<Value>(
            &tokenfold_adapters::sdk::retrieve_tool_json("openai_chat").unwrap()
        )
        .unwrap()]);
        request.respond(Response::from_string("{}")).unwrap();
        assert_eq!(wire, expected.to_string().as_bytes());
    });
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{upstream}"),
        &[
            "--workers",
            "1",
            "--fidelity",
            "reversible",
            "--representation",
            "json",
            "--retrieval-store-path",
            root.to_str().unwrap(),
        ],
        &[("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "default")],
    );
    let response = ureq::post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Store-Originals", "true")
        .send(original.as_bytes());
    upstream_task.join().unwrap();
    assert_eq!(
        response.unwrap().headers()["x-tokenfold-status"],
        "compressed"
    );
    drop(proxy);
    std::fs::remove_dir_all(root).unwrap();
}

fn with_client_retrieve_alias(route: &str, body: &str) -> String {
    if route == "/v1/responses" {
        let mut replay: serde_json::Value = serde_json::from_str(body).unwrap();
        replay["tools"] = serde_json::json!([{"type":"namespace","name":"mcp__tokenfold","tools":replay["tools"]}]);
        replay.to_string()
    } else {
        body.replace(
            "\"name\":\"tokenfold_retrieve\"",
            "\"name\":\"mcp__tokenfold__tokenfold_retrieve\"",
        )
    }
}

#[test]
fn reversible_forwarding_refusals_publish_neither_markers_nor_originals() {
    let [(chat, _, _, body), (_, _, _, messages), _] =
        reversible_provider_inputs(&reversible_tool_rows());
    let secret = "sk-proj-synthetic_never_forward_test_value";
    let masked = body.replace("summarize the queue", secret);
    let cases = [
        ("missing consent", chat, body.as_str(), "mine", false, false),
        ("wrong namespace", chat, body.as_str(), "other", true, false),
        ("bypass", chat, body.as_str(), "mine", true, true),
        ("malformed", chat, "{", "mine", true, false),
        ("mandatory mask", chat, masked.as_str(), "mine", true, false),
        (
            "count only",
            "/v1/messages/count_tokens",
            messages.as_str(),
            "mine",
            true,
            false,
        ),
        ("quota", chat, body.as_str(), "mine", true, false),
    ];
    let (upstream, received) = spawn_echo_upstream_for(cases.len() + 4);
    let call = |proxy: &ProxyProcess, route, input: &str, namespace, consent, bypassed| {
        let mut request = ureq::post(proxy.url(route))
            .header("Content-Type", "application/json")
            .header("X-TokenFold-Retrieve-Store", namespace);
        if consent {
            request = request.header("X-TokenFold-Store-Originals", "true");
        }
        if bypassed {
            request = request.header("X-TokenFold-Mode", "passthrough");
        }
        let response = request.send(input.as_bytes()).unwrap();
        let sent = String::from_utf8(received.lock().unwrap().clone()).unwrap();
        assert!(!sent.contains("$tf_ref") && !sent.contains("tokenfold_retrieve"));
        assert!(!sent.contains(secret));
        (response, sent)
    };
    // Use distinct roots: quota must refuse the full candidate rather than partially store it.
    for (mode, cases) in [
        ("reversible", &cases[..6]),
        ("quota", &cases[6..]),
        ("observe", &cases[6..]),
        ("lossless", &cases[6..]),
        ("disabled", &cases[6..]),
        ("zero deadline", &cases[6..]),
    ] {
        let root = unique_temp_path(mode);
        let mut args = vec![
            "--fidelity",
            if mode == "lossless" {
                "lossless"
            } else {
                "reversible"
            },
            "--retrieval-store-path",
            root.to_str().unwrap(),
            "--observations",
        ];
        if mode == "quota" {
            args.extend(["--retrieval-max-store-bytes", "1000"]);
        }
        if mode == "observe" {
            args.push("--observe");
        }
        if mode == "disabled" {
            args.push("--no-compress");
        }
        let mut env = vec![("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "mine")];
        if mode == "zero deadline" {
            env.push(("TOKENFOLD_POLICY_DEADLINE_MS", "0"));
        }
        let proxy = ProxyProcess::start_with_env(&format!("http://{upstream}"), &args, &env);
        for &(case, route, input, namespace, consent, bypassed) in cases {
            let (response, sent) = call(&proxy, route, input, namespace, consent, bypassed);
            if mode == "quota" {
                assert_eq!(
                    response.headers()["x-tokenfold-skip-reason"],
                    "store_unavailable"
                );
            }
            if case != "mandatory mask" {
                assert_eq!(sent, input, "{mode} {case}");
            }
        }
        drop(proxy);
        for namespace in ["mine", "other"] {
            let dir = root.join(namespace);
            if dir.exists() {
                assert!(
                    std::fs::read_dir(dir).unwrap().all(|entry| entry
                        .unwrap()
                        .path()
                        .extension()
                        .is_none_or(|ext| ext != "bin")),
                    "{mode} wrote an original"
                );
            }
        }
        if root.exists() {
            let resolved = root.canonicalize().unwrap();
            assert_eq!(
                resolved.parent(),
                Some(std::env::temp_dir().canonicalize().unwrap().as_path())
            );
            std::fs::remove_dir_all(resolved).unwrap();
        }
    }
}

const COMPACT_SCHEMA: &[&str] = &["--cache-mode", "token", "--tool-schema", "compact"];
const CHAT_TOOL_SCHEMA: &[u8] = br#"{
    "model": "gpt-4o", "messages": [{"role":"user","content":"Find a title"}],
    "tools": [{"type":"function","function":{"name":"lookup","description":"Find titles",
        "parameters":{"$schema":"https://json-schema.org/draft/2020-12/schema",
            "type":"object","title":"Search","$comment":"annotation-canary",
            "properties":{"title":{"type":"string","description":"Book title","examples":["A","B"]}},
            "required":["title"],"additionalProperties":false}}}]
}"#;

fn stabilization_request(tool: serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "model":"gpt-4o",
        "messages":[{"role":"user","content":"Search"}],
        "tools":[tool]
    }))
    .unwrap()
}

#[test]
fn stabilization_converges_on_identical_tool_bytes_and_receipts_only_changes() {
    let root = unique_temp_path("stabilization_receipts");
    std::fs::create_dir(&root).unwrap();
    let (addr, received) = spawn_echo_upstream_for(3);
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{addr}"),
        &["--stabilize", "--receipts-dir", root.to_str().unwrap()],
        &[("TOKENFOLD_POLICY_DEADLINE_MS", "1000")],
    );
    use serde_json::json;
    let properties = json!({"z":{"type":"string"},"a":{"type":"integer"}});
    let parameters = json!({"type":"object","properties":properties});
    let canonical = stabilization_request(json!({
        "function":{"description":"Find books","name":"search",
            "parameters":{"properties":properties,"type":"object"}},
        "type":"function"
    }));
    for function in [
        json!({"parameters":parameters,"name":"search","description":"Find books"}),
        json!({"name":"search","parameters":parameters,"description":"Find books"}),
    ] {
        let body = stabilization_request(json!({"type":"function","function":function}));
        let response = ureq::post(proxy.url("/v1/chat/completions"))
            .header("Content-Type", "application/json")
            .send(body.as_slice())
            .unwrap();
        assert_eq!(
            response.headers()["x-tokenfold-stabilized"],
            "tool,function,schema"
        );
        let id = response.headers()["x-tokenfold-receipt-id"]
            .to_str()
            .unwrap();
        let path = root.join(format!("{id}.receipt.json"));
        assert_eq!(body_text(response), r#"{"echo":true}"#);
        assert_eq!(received.lock().unwrap().as_slice(), canonical.as_slice());
        let raw = wait_for_receipt(&path);
        assert!(!raw.contains("Find books"));
        let receipt: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert!(tokenfold_core::proxy_receipt::read_verified(raw.as_bytes()).is_ok());
        assert_eq!(receipt["fidelity"], "lossy");
        assert_eq!(
            receipt["stabilization"],
            serde_json::json!(["tool", "function", "schema"])
        );
        std::fs::remove_file(path).unwrap();
    }
    let response = ureq::post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .send(canonical.as_slice())
        .unwrap();
    assert!(response.headers().get("x-tokenfold-stabilized").is_none());
    assert_eq!(body_text(response), r#"{"echo":true}"#);
    assert_eq!(received.lock().unwrap().as_slice(), canonical.as_slice());
    drop(proxy);
    std::fs::remove_file(root.join(".tokenfold-receipts.lock")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn stabilization_handles_flat_responses_and_messages_tools_without_chat_units() {
    for (path, body, expected) in [
        (
            "/v1/responses",
            r#"{"model":"gpt-4o","input":"Search","tools":[{"type":"function","name":"find"}]}"#,
            r#"{"model":"gpt-4o","input":"Search","tools":[{"name":"find","type":"function"}]}"#,
        ),
        (
            "/v1/messages",
            r#"{"model":"claude-sonnet-4-6","messages":[{"role":"user","content":"Search"}],"max_tokens":64,"tools":[{"name":"find","input_schema":{"type":"object"}}]}"#,
            r#"{"model":"claude-sonnet-4-6","messages":[{"role":"user","content":"Search"}],"max_tokens":64,"tools":[{"input_schema":{"type":"object"},"name":"find"}]}"#,
        ),
    ] {
        let (addr, received) = spawn_echo_upstream();
        let proxy = ProxyProcess::start_with_env(
            &format!("http://{addr}"),
            &["--stabilize"],
            &[("TOKENFOLD_POLICY_DEADLINE_MS", "1000")],
        );
        let response = ureq::post(proxy.url(path))
            .header("Content-Type", "application/json")
            .send(body.as_bytes())
            .unwrap();
        assert_eq!(response.headers()["x-tokenfold-stabilized"], "tool");
        assert_eq!(body_text(response), r#"{"echo":true}"#);
        assert_eq!(received.lock().unwrap().as_slice(), expected.as_bytes());
    }
}

#[test]
fn stabilization_respects_default_observe_bypass_and_cache_control() {
    for mode in [
        "default",
        "observe",
        "bypass",
        "cache_control",
        "idempotency",
    ] {
        let flags: &[&str] = match mode {
            "default" => &[],
            "observe" => &["--stabilize", "--observe"],
            _ => &["--stabilize"],
        };
        let (addr, received) = spawn_echo_upstream();
        let proxy = ProxyProcess::start(&format!("http://{addr}"), flags);
        let mut tool = serde_json::json!({"type":"function","function":{
            "name":"search","description":"Find books","parameters":{"type":"object","properties":{}}
        }});
        if mode == "cache_control" {
            tool["cache_control"] = serde_json::json!({"type":"ephemeral"});
        }
        let body = stabilization_request(tool);
        let mut request = ureq::post(proxy.url("/v1/chat/completions"))
            .header("Content-Type", "application/json");
        if mode == "idempotency" {
            request = request.header("Idempotency-Key", "fixture");
        }
        if mode == "bypass" {
            request = request.header("X-TokenFold-Bypass", "true");
        }
        let response = request.send(body.as_slice()).unwrap();
        assert!(
            response.headers().get("x-tokenfold-stabilized").is_none(),
            "{mode}"
        );
        assert_eq!(body_text(response), r#"{"echo":true}"#);
        assert_eq!(
            received.lock().unwrap().as_slice(),
            body.as_slice(),
            "{mode}"
        );
    }
}

#[test]
fn tool_schema_compaction_only_removes_annotations_and_receipts_lossy_fidelity() {
    let root = unique_temp_path("tool_schema_receipts");
    std::fs::create_dir(&root).unwrap();
    let (addr, received) = spawn_echo_upstream();
    let mut flags = COMPACT_SCHEMA.to_vec();
    flags.extend(["--receipts-dir", root.to_str().unwrap()]);
    let proxy = ProxyProcess::start(&format!("http://{addr}"), &flags);
    let response = ureq::post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .send(CHAT_TOOL_SCHEMA)
        .unwrap();
    let headers = response.headers();
    assert_eq!(headers["x-tokenfold-applied"], "tool_schema_compaction");
    assert_eq!(
        headers["x-tokenfold-applied-versions"],
        "tool_schema_compaction@1.0.0"
    );
    let id = headers["x-tokenfold-receipt-id"].to_str().unwrap();
    let path = root.join(format!("{id}.receipt.json"));
    assert_eq!(body_text(response), r#"{"echo":true}"#);
    let mut expected: serde_json::Value = serde_json::from_slice(CHAT_TOOL_SCHEMA).unwrap();
    expected["tools"][0]["function"]["parameters"] = serde_json::json!({
        "type":"object","properties":{"title":{"type":"string","description":"Book title"}},
        "required":["title"],"additionalProperties":false
    });
    let forwarded: serde_json::Value = serde_json::from_slice(&received.lock().unwrap()).unwrap();
    assert_eq!(forwarded, expected);
    let raw = wait_for_receipt(&path);
    assert!(!raw.contains("annotation-canary"));
    let receipt: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(receipt["fidelity"], "lossy");
    assert!(receipt["saved_tokens"].as_u64().unwrap() > 0);
    drop(proxy);
    std::fs::remove_file(path).unwrap();
    std::fs::remove_file(root.join(".tokenfold-receipts.lock")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn tool_schema_compaction_preserves_wire_on_default_observe_bypass_disable_and_deadline() {
    for mode in ["default", "observe", "bypass", "disable", "deadline"] {
        let (addr, received) = spawn_echo_upstream();
        let mut flags = COMPACT_SCHEMA.to_vec();
        let mut env = Vec::new();
        match mode {
            "default" => flags.clear(),
            "observe" => flags.push("--observe"),
            "disable" => flags.extend(["--disable", "schema_compaction"]),
            "deadline" => env.push(("TOKENFOLD_POLICY_DEADLINE_MS", "0")),
            _ => {}
        }
        let proxy = ProxyProcess::start_with_env(&format!("http://{addr}"), &flags, &env);
        let mut request = ureq::post(proxy.url("/v1/chat/completions"))
            .header("Content-Type", "application/json");
        if mode == "bypass" {
            request = request.header("X-TokenFold-Bypass", "true");
        }
        let response = request.send(CHAT_TOOL_SCHEMA).unwrap();
        if mode == "deadline" {
            assert_eq!(response.headers()["x-tokenfold-skip-reason"], "deadline");
        }
        assert_eq!(body_text(response), r#"{"echo":true}"#);
        assert_eq!(
            received.lock().unwrap().as_slice(),
            CHAT_TOOL_SCHEMA,
            "{mode}"
        );
    }
}

#[test]
fn envelope_minification_requires_token_mode_and_rejects_incompatible_policy() {
    let verify = |args: &[&str], expected| {
        let output = Command::new(bin())
            .args(["--upstream", "https://example.invalid"])
            .args(args)
            .env_remove("TOKENFOLD_CONFIG")
            .env_remove("TOKENFOLD_PROXY_CONFIG")
            .env_remove("TOKENFOLD_PROXY_CACHE_MODE")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains(expected));
    };
    verify(&["--envelope-minify"], "requires --cache-mode token");
    verify(
        &[
            "--cache-mode",
            "token",
            "--envelope-minify",
            "--fidelity",
            "reversible",
        ],
        "cannot be combined",
    );
    verify(
        &[
            "--cache-mode",
            "token",
            "--envelope-minify",
            "--observations",
        ],
        "cannot be combined",
    );
    let file = unique_temp_path("envelope_frozen_prefix").with_extension("toml");
    std::fs::write(
        &file,
        "[proxy]\nenvelope_minify = true\n[policy]\nfrozen_prefix_messages = 1\n",
    )
    .unwrap();
    let output = Command::new(bin())
        .args(["--upstream", "https://example.invalid", "--config"])
        .arg(&file)
        .env("TOKENFOLD_PROXY_CACHE_MODE", "token")
        .env_remove("TOKENFOLD_PROXY_ENVELOPE_MINIFY")
        .output()
        .unwrap();
    std::fs::remove_file(file).unwrap();
    assert_eq!(output.status.code(), Some(5));
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot be combined"));
}

#[test]
fn stable_default_preserves_the_envelope_and_rewrites_only_an_eligible_unit() {
    let (upstream_addr, received) = spawn_echo_upstream();
    let proxy = ProxyProcess::start(
        &format!("http://{upstream_addr}"),
        &["--retrieval-backend", "memory"],
    );
    let mut body = chat_with_one_tool_result();
    let original = body["messages"][2]["content"].as_str().unwrap().to_owned();
    let value: serde_json::Value = serde_json::from_str(&original).unwrap();
    let pretty = serde_json::to_string_pretty(&value).unwrap();
    body["messages"][2]["content"] = pretty.clone().into();
    let raw_body = serde_json::to_string_pretty(&body).unwrap();
    let expected = raw_body.replace(
        &serde_json::to_string(&pretty).unwrap(),
        &serde_json::to_string(&original).unwrap(),
    );

    let _ = ureq::post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Store-Originals", "true")
        .send(raw_body.as_bytes())
        .unwrap();

    let forwarded = received.lock().unwrap().clone();
    assert!(
        forwarded == expected.as_bytes(),
        "stable default must rewrite only the tool result, not the envelope"
    );
    let events = wait_for_events(&proxy, 1);
    let event = &events[0];
    assert!(!event.estimator.as_ref().unwrap().is_exact);
    assert_eq!(event.local_before_tokens, Some(raw_body.len().div_ceil(4)));
    assert_eq!(event.local_after_tokens, Some(forwarded.len().div_ceil(4)));
    let hash = tokenfold_core::retrieval_store::hex_sha256(raw_body.as_bytes());
    assert!(matches!(
        ureq::get(proxy.url(&format!("/v1/retrieve/{hash}"))).call(),
        Err(ureq::Error::StatusCode(404))
    ));
}

#[test]
fn stable_chat_preserves_text_part_layout_and_replays_its_lossless_edits() {
    use serde_json::json;

    let (upstream_addr, received) = spawn_echo_upstream_for(2);
    let proxy = ProxyProcess::start(
        &format!("http://{upstream_addr}"),
        &[
            "--workers",
            "1",
            "--retrieval-backend",
            "memory",
            "--upstream-timeout-secs",
            "5",
        ],
    );
    let pretty = r#"{   "rows" : [ 1, 2, 3, 4 ]  }"#;
    let mut body = chat_with_one_tool_result();
    body["messages"][2]["content"] = json!([
        {"type":"text", "text":pretty},
        {"type":"text", "text":"Keep this note and treat the parts separately."}
    ]);
    let raw = serde_json::to_string_pretty(&body).unwrap();
    let expected = raw.replacen(
        &serde_json::to_string(pretty).unwrap(),
        &serde_json::to_string(r#"{"rows":[1,2,3,4]}"#).unwrap(),
        1,
    );
    let post = |wire: &str| {
        ureq::post(proxy.url("/v1/chat/completions"))
            .header("Content-Type", "application/json")
            .header("X-TokenFold-Session-Id", "chat-parts-loopback")
            .send(wire.as_bytes())
            .unwrap();
        assert_eq!(*received.lock().unwrap(), expected.as_bytes());
    };
    post(&raw);
    post(&expected);
}

#[test]
fn enabling_observations_shrinks_only_the_tool_result() {
    let (upstream_addr, received) = spawn_echo_upstream();
    let config = unique_temp_path("portable_observation_digest_config");
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{upstream_addr}"),
        &["--observations", "--representation", "folded"],
        &[("TOKENFOLD_CONFIG_DIR", config.to_str().unwrap())],
    );
    let baseline = chat_with_one_tool_result();
    let raw_body = serde_json::to_vec(&baseline).unwrap();

    let response = ureq::post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .send(&raw_body[..])
        .unwrap();
    let headers = response.headers();
    assert_eq!(headers["x-tokenfold-status"], "compressed");
    assert_eq!(headers["x-tokenfold-estimator"], "heuristic");
    assert_eq!(headers["x-tokenfold-applied"], "observation");
    assert_eq!(headers["x-tokenfold-format"], "openai_json");
    assert_eq!(
        headers["x-tokenfold-original-tokens"],
        raw_body.len().div_ceil(4).to_string()
    );
    let after = received.lock().unwrap().len().div_ceil(4);
    assert_eq!(headers["x-tokenfold-compressed-tokens"], after.to_string());
    assert!(
        headers["x-tokenfold-savings-pct"]
            .to_str()
            .unwrap()
            .parse::<f64>()
            .unwrap()
            > 0.0
    );
    let expected = host_feature_digest(&proxy);
    assert_eq!(
        expected,
        "af5e461f968e5177380f8285bd0b3dba7c9d995ea67398bea7dce76a3ad43e70"
    );
    assert_eq!(
        response.headers()["x-tokenfold-feature-digest"]
            .to_str()
            .unwrap(),
        expected
    );
    assert_eq!(
        wait_for_events(&proxy, 1)[0].feature_digest.as_deref(),
        Some(expected.as_str())
    );

    let forwarded = received.lock().unwrap().clone();
    assert!(
        forwarded.len() < raw_body.len(),
        "expected a smaller forwarded body: {} vs {}",
        forwarded.len(),
        raw_body.len()
    );

    // The envelope survives intact; only the result string is rewritten.
    let candidate: serde_json::Value = serde_json::from_slice(&forwarded).unwrap();
    assert_eq!(candidate["model"], baseline["model"]);
    assert_eq!(candidate["messages"][0], baseline["messages"][0]);
    assert_eq!(candidate["messages"][1], baseline["messages"][1]);
    assert_eq!(candidate["messages"][2]["tool_call_id"], "call_0");
    assert!(
        candidate["messages"][2]["content"].as_str().unwrap().len()
            < baseline["messages"][2]["content"].as_str().unwrap().len()
    );
}

#[test]
fn provider_forwarding_matches_the_chat_golden_and_honors_responses_bypass() {
    let (addr, captured) = spawn_echo_upstream_for(2);
    let proxy = ProxyProcess::start(
        &format!("http://{addr}"),
        &[
            "--observations",
            "--observation-min-content-bytes",
            "0",
            "--representation",
            "json",
            "--workers",
            "1",
        ],
    );
    let client: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    let fixtures: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/sdk-prepare/requests.json"
    ))
    .unwrap();
    for (protocol, route, active) in [
        ("openai_chat", "/v1/chat/completions", true),
        ("openai_responses", "/v1/responses", false),
    ] {
        let fixture = fixtures
            .iter()
            .find(|item| item["call"]["protocol"] == protocol)
            .unwrap();
        let input = fixture["call"]["request"].as_str().unwrap();
        let expected = if active {
            fixture["expected"]["output"].as_str().unwrap()
        } else {
            input
        };
        let mut request = client
            .post(proxy.url(route))
            .header("Content-Type", "application/json");
        if !active {
            request = request.header("X-TokenFold-Mode", "passthrough");
        }
        let response = request.send(input.as_bytes()).unwrap();
        assert_eq!(response.status(), 200, "{protocol}");
        if !active {
            assert_eq!(
                response.headers()["x-tokenfold-skip-reason"],
                "client_bypass"
            );
        }
        let digest = response.headers()["x-tokenfold-feature-digest"]
            .to_str()
            .unwrap();
        assert_eq!(digest.len(), 64, "{protocol}");
        assert!(
            digest.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "{protocol}"
        );
        assert_eq!(*captured.lock().unwrap(), expected.as_bytes(), "{protocol}");
        body_text(response);
    }
}

#[test]
fn observation_guard_only_probes_an_authorized_store_namespace() {
    let root = unique_temp_path("observation_stored_guard");
    let store = tokenfold_core::retrieval_store::RetrievalStore::filesystem(&root);
    let body = chat_with_one_tool_result();
    let content = body["messages"][2]["content"].as_str().unwrap();
    for namespace in ["mine", "other"] {
        store.store(content.as_bytes(), namespace, None).unwrap();
    }
    let raw = body.to_string();
    let mut outputs = Vec::new();
    for namespace in ["mine", "other"] {
        let (upstream, received) = spawn_echo_upstream();
        let proxy = ProxyProcess::start_with_env(
            &format!("http://{upstream}"),
            &[
                "--observations",
                "--representation",
                "folded",
                "--retrieval-store-path",
                root.to_str().unwrap(),
            ],
            &[("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "mine")],
        );
        let response = ureq::post(proxy.url("/v1/chat/completions"))
            .header("Content-Type", "application/json")
            .header("X-TokenFold-Retrieve-Store", namespace)
            .send(raw.as_bytes())
            .unwrap();
        assert_eq!(response.status(), 200);
        outputs.push(received.lock().unwrap().clone());
    }
    std::fs::remove_dir_all(root).unwrap();
    assert!(
        outputs[0] == raw.as_bytes(),
        "authorized stored result was rewritten"
    );
    assert!(
        outputs[1].len() < raw.len(),
        "unauthorized lookup affected compression"
    );
}

#[test]
fn observations_keep_compact_json_tool_results_readable_by_default() {
    let (upstream, received) = spawn_echo_upstream();
    let proxy = ProxyProcess::start(&format!("http://{upstream}"), &["--observations"]);
    let compact = chat_with_one_tool_result().to_string();
    let response = ureq::post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .send(compact.as_bytes())
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(received.lock().unwrap().as_slice(), compact.as_bytes());
}

#[test]
fn the_threshold_flag_suppresses_small_results() {
    let (upstream_addr, received) = spawn_echo_upstream();
    let raw_body = serde_json::to_vec(&chat_with_one_tool_result()).unwrap();
    // Above the request's own size, so nothing qualifies.
    let threshold = (raw_body.len() + 1).to_string();
    let proxy = ProxyProcess::start(
        &format!("http://{upstream_addr}"),
        &[
            "--observations",
            "--representation",
            "folded",
            "--observation-min-content-bytes",
            &threshold,
        ],
    );

    let _ = ureq::post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .send(&raw_body[..])
        .unwrap();

    assert_eq!(received.lock().unwrap().clone(), raw_body);
}

#[test]
fn owned_provider_routes_forward_the_exact_unit_goldens() {
    let fixtures: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/sdk-prepare/requests.json"
    ))
    .unwrap();
    let cases = [
        ("/v1/chat/completions", 0, true),
        ("/router/openai/chat/completions?fixture=1", 0, true),
        ("/router/anthropic/v1/messages", 1, true),
        ("/v1/messages", 1, true),
        ("/v1/responses", 2, true),
        ("/backend-api/codex/responses", 2, true),
        ("/v1/responses", 3, true),
        ("/v1/mail/messages", 1, false),
        ("/v1/messages/count_tokens/extra", 1, false),
        ("/v1/responses/retrieve", 2, false),
        ("/v1/other?route=/v1/responses", 2, false),
    ];
    let (upstream, received) = spawn_echo_upstream_for(cases.len());
    let proxy = ProxyProcess::start(
        &format!("http://{upstream}"),
        &["--observations", "--observation-min-content-bytes", "0"],
    );
    let mut digests = [None, None, None];
    for (route, idx, owned) in cases {
        let fixture = &fixtures[idx];
        let mut original = fixture["call"]["request"].as_str().unwrap().to_owned();
        let mut expected = if owned {
            fixture["expected"]["output"].as_str().unwrap().to_owned()
        } else {
            original.clone()
        };
        if route == "/v1/messages" {
            let system = r#""system":[{"type":"text","text":"Keep  this","cache_control":{"type":"ephemeral"}}],"#;
            assert!(original.contains(system));
            original = original.replace(system, "");
            expected = expected.replace(system, "");
        }
        let response = ureq::post(proxy.url(route))
            .header("Content-Type", "application/json")
            .send(original.as_bytes())
            .unwrap();
        let digest = response.headers()["x-tokenfold-feature-digest"].clone();
        if owned {
            let adapter = if idx == 3 { 2 } else { idx };
            assert_eq!(
                digests[adapter].get_or_insert_with(|| digest.clone()),
                &digest
            );
        }
        assert_eq!(body_text(response), r#"{"echo":true}"#);
        let sent = received.lock().unwrap();
        assert_eq!(std::str::from_utf8(&sent).unwrap(), expected, "{route}");
    }
    let [chat, anthropic, responses] = digests;
    assert_ne!(chat, anthropic);
    assert_ne!(chat, responses);
    assert_ne!(anthropic, responses);
}

#[test]
fn anthropic_reversible_count_reuses_only_already_published_originals() {
    use serde_json::{Value, json};
    use tokenfold_core::token_estimator::configured_estimator;

    let root = unique_temp_path("reversible-count-parity");
    let store = root.join("originals");
    let session = root.join("session.json");
    std::fs::create_dir_all(&root).unwrap();
    let ledger = tokenfold_adapters::session::SessionLedger::open_persistent(
        &session,
        Duration::from_secs(3600),
        8,
    )
    .unwrap();
    ledger.commit(
        Some("prior"),
        &["previous observation".to_owned()],
        Instant::now(),
    );
    drop(ledger);
    let initial_session = std::fs::read(&session).unwrap();

    let [_, (_, unit_path, _, input), _] = reversible_provider_inputs(&reversible_tool_rows());
    let messages = "/mounted/v1/messages";
    let count = "/mounted/v1/messages/count_tokens";
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let upstream_addr = upstream.server_addr().to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    let upstream_task = thread::spawn(move || {
        for route in [count, messages, count, count] {
            let mut req = upstream
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
                .unwrap();
            assert_eq!(req.url(), route);
            let mut bytes = Vec::new();
            req.as_reader().read_to_end(&mut bytes).unwrap();
            let mut sent: Value = serde_json::from_slice(&bytes).unwrap();
            let generation_max = sent.as_object_mut().unwrap().shift_remove("max_tokens");
            assert_eq!(generation_max.is_some(), route == messages);
            let tokens = configured_estimator().count_bytes(sent.to_string().as_bytes());
            let reply = if route == count {
                json!({"input_tokens":tokens})
            } else {
                json!({"usage":{"input_tokens":tokens,"output_tokens":1}})
            };
            tx.send(sent).unwrap();
            req.respond(
                Response::from_string(reply.to_string())
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
            )
            .unwrap();
        }
    });
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{upstream_addr}"),
        &[
            "--fidelity",
            "reversible",
            "--workers",
            "1",
            "--observation-ledger-path",
            session.to_str().unwrap(),
            "--retrieval-store-path",
            store.to_str().unwrap(),
            "--retrieval-max-store-bytes",
            "100000",
        ],
        &[("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "count-test")],
    );
    let count_input = input.replace(r#""max_tokens":256,"#, "");
    assert_ne!(count_input, input);
    let post = |route, input: &str| {
        let response = ureq::post(proxy.url(route))
            .header("Content-Type", "application/json")
            .header("X-TokenFold-Store-Originals", "true")
            .header("X-TokenFold-Retrieve-Store", "count-test")
            .header("X-TokenFold-Session-Id", "prior")
            .send(input.as_bytes())
            .unwrap();
        let headers = response.headers().clone();
        let reply: Value = serde_json::from_str(&body_text(response)).unwrap();
        let sent = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        (headers, reply, sent)
    };
    let (cold_headers, cold_count, cold) = post(count, &count_input);
    assert!(
        cold.get("tools").is_none(),
        "count sent a marker tool with no stored originals"
    );
    assert!(!store.exists(), "count created retrieval state");

    let (generation_headers, generated, generation_wire) = post(messages, &input);
    assert!(
        cold_count["input_tokens"].as_u64().unwrap()
            > generated["usage"]["input_tokens"].as_u64().unwrap(),
        "the read-only count before publication is not the first reversible generation count"
    );
    let marked: Value = serde_json::from_str(
        generation_wire
            .pointer(unit_path)
            .unwrap()
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let hash = marked["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|row| row["$tf_ref"]["hash"].as_str())
        .unwrap();
    let entry = store.join("count-test").join(format!("{hash}.meta.json"));
    let data = store.join("count-test").join(format!("{hash}.bin"));
    let meta = std::fs::File::options().write(true).open(entry).unwrap();
    let sentinel = std::time::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    meta.set_modified(sentinel).unwrap();
    drop(meta);

    let (count_headers, counted, count_wire) = post(count, &count_input);
    assert!(
        count_wire == generation_wire,
        "same-policy count did not use the published plan"
    );
    assert_eq!(counted["input_tokens"], generated["usage"]["input_tokens"]);
    assert_eq!(
        count_headers["x-tokenfold-feature-digest"],
        generation_headers["x-tokenfold-feature-digest"]
    );
    assert_eq!(
        cold_headers["x-tokenfold-skip-reason"],
        "count_originals_unavailable"
    );
    let meta = store.join("count-test").join(format!("{hash}.meta.json"));
    assert_eq!(
        std::fs::metadata(meta).unwrap().modified().unwrap(),
        sentinel,
        "count renewed retention"
    );
    assert_eq!(
        std::fs::read(&session).unwrap(),
        initial_session,
        "count updated the persistent session"
    );

    let length = std::fs::metadata(&data).unwrap().len() as usize;
    std::fs::write(&data, vec![b'x'; length]).unwrap();
    let (refused_headers, _, refused) = post(count, &count_input);
    assert!(
        refused == cold,
        "unverified original must keep the unpruned count input"
    );
    assert_eq!(
        refused_headers["x-tokenfold-skip-reason"],
        "count_originals_unavailable"
    );
    assert_eq!(
        std::fs::read(data).unwrap(),
        vec![b'x'; length],
        "count repaired the store as a side effect"
    );
    upstream_task.join().unwrap();
    drop(proxy);
    assert_eq!(
        root.canonicalize().unwrap().parent(),
        Some(std::env::temp_dir().canonicalize().unwrap().as_path())
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn responses_search_folding_is_explicit_lossless_and_prefix_stable() {
    use serde_json::{Value, json};
    use tokenfold_core::{DecodeFormat, decode};

    let fixture: Value = serde_json::from_str(include_str!(
        "../../../eval/research/replay_holdouts/codex-search.json"
    ))
    .unwrap();
    let turns = fixture["appended"].as_array().unwrap();
    let recipe = "mixed_sections,log_field_fold,json_minify,json_field_fold";
    let flags = [
        "--representation",
        "folded",
        "--compressors",
        recipe,
        "--disable",
        "mixed_sections",
    ];
    for (args, enabled) in [
        (&[][..], false),
        (&flags[..2], false),
        (&flags[2..4], false),
        (
            &[
                "--representation",
                "folded",
                "--compressors",
                "mixed_sections",
            ][..],
            false,
        ),
        (
            &[
                "--representation",
                "folded",
                "--compressors",
                recipe,
                "--disable",
                "log_field_fold",
            ][..],
            false,
        ),
        (&flags[..4], true),
        (&flags[..], false),
    ] {
        let (upstream, received) = spawn_echo_upstream_for(turns.len());
        let proxy = ProxyProcess::start_with_env(
            &format!("http://{upstream}"),
            args,
            &[("TOKENFOLD_POLICY_DEADLINE_MS", "1000")],
        );
        let mut request = fixture["envelope"].clone();
        request["input"] = json!([]);
        let mut prefix = Vec::new();
        for turn in turns {
            request["input"]
                .as_array_mut()
                .unwrap()
                .extend(turn.as_array().unwrap().iter().cloned());
            let wire = serde_json::to_vec(&request).unwrap();
            let response = ureq::post(proxy.url("/v1/responses"))
                .header("Content-Type", "application/json")
                .header("X-TokenFold-Session-Id", "search-holdout")
                .send(wire.as_slice())
                .unwrap();
            assert_eq!(body_text(response), r#"{"echo":true}"#);
            let sent = received.lock().unwrap();
            if !enabled {
                assert_eq!(*sent, wire, "{args:?}");
                continue;
            }
            assert!(sent.starts_with(&prefix));
            prefix = sent.strip_suffix(b"]}").unwrap().to_vec();
            let mut restored: Value = serde_json::from_slice(&sent).unwrap();
            for (index, item) in restored["input"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .enumerate()
            {
                if item["type"] == "function_call_output" {
                    let folded = item["output"].as_str().unwrap();
                    assert!(
                        folded.len() < request["input"][index]["output"].as_str().unwrap().len()
                    );
                    let bytes = decode(folded.as_bytes(), DecodeFormat::Text).unwrap();
                    item["output"] = String::from_utf8(bytes).unwrap().into();
                }
            }
            assert_eq!(serde_json::to_vec(&restored).unwrap(), wire);
        }
    }
}

fn tool_result_requests(text: &str) -> [(&'static str, serde_json::Value, &'static str); 2] {
    use serde_json::json;
    [
        (
            "/v1/messages",
            json!({"model":"claude-sonnet-4-6","max_tokens":64,"messages":[
                {"role":"user","content":"Check routes"},
                {"role":"assistant","content":[{"type":"tool_use","id":"c1","name":"Bash","input":{}}]},
                {"role":"user","content":[{"type":"tool_result","tool_use_id":"c1","content":text}]}
            ]}),
            "/messages/2/content/0/content",
        ),
        (
            "/v1/responses",
            json!({"model":"gpt-4o","input":[
                {"role":"user","content":"Check routes"},
                {"type":"function_call","call_id":"c1","name":"shell_command","arguments":"{}"},
                {"type":"function_call_output","call_id":"c1","output":text}
            ]}),
            "/input/2/output",
        ),
    ]
}

#[test]
fn fixed_columns_require_an_explicit_recipe_and_restore_both_tool_formats() {
    use serde_json::{Value, json};
    let base = "mixed_sections,log_field_fold,json_minify,json_field_fold";
    let recipe = format!("{base},json_fixed_columns");
    let args = [
        "--representation",
        "folded",
        "--compressors",
        &recipe,
        "--disable",
        "json_fixed_columns",
    ];
    let rows = (0..36)
        .map(|id| json!({"region":"north-east","id":id,"state":"ready","slot":id+1}))
        .collect::<Vec<_>>();
    let text = serde_json::to_string(&rows).unwrap();
    for (flags, enabled) in [
        (&args[..4], true),
        (&args[..], false),
        (
            &["--representation", "folded", "--compressors", base][..],
            false,
        ),
    ] {
        let (upstream, received) = spawn_echo_upstream_for(2);
        let proxy = ProxyProcess::start_with_env(
            &format!("http://{upstream}"),
            flags,
            &[("TOKENFOLD_POLICY_DEADLINE_MS", "1000")],
        );
        for (route, req, path) in tool_result_requests(&text) {
            let wire = serde_json::to_vec(&req).unwrap();
            let response = ureq::post(proxy.url(route))
                .header("Content-Type", "application/json")
                .send(wire.as_slice())
                .unwrap();
            assert_eq!(body_text(response), r#"{"echo":true}"#);
            let sent = received.lock().unwrap();
            let mut restored: Value = serde_json::from_slice(&sent).unwrap();
            let item = restored.pointer_mut(path).unwrap();
            let folded = item.as_str().unwrap();
            assert_eq!(folded.contains("all_rows_v1"), enabled, "{route} {flags:?}");
            assert!(folded.len() < text.len());
            *item = String::from_utf8(
                tokenfold_core::decode(folded.as_bytes(), tokenfold_core::DecodeFormat::Json)
                    .unwrap(),
            )
            .unwrap()
            .into();
            assert_eq!(restored, req);
        }
    }
}

#[test]
fn mixed_tool_recipe_factors_repeated_lines_without_changing_the_envelope() {
    use serde_json::Value;
    use tokenfold_core::{DecodeFormat, decode};

    let flags = [
        "--representation",
        "folded",
        "--compressors",
        "mixed_sections,log_field_fold,json_minify,json_field_fold",
    ];
    let samples = [
        "def route_N(station):\n    return station.distance + N\n",
        "N,northern,west,open\n",
        "[routes.rN]\nregion = \"west\"\nnumber = N\n",
        "[routeN]\nregion=west\nnumber=N\n",
        "route_N:\n  platform: N\n  region: west\n",
        "<p class=\"route\">Platform N</p>\n",
        "diff --git a/rN b/rN\n--- a/rN\n+++ b/rN\n@@ -1 +1 @@\n-old N\n+new N\n",
        "src/network/services/route_N.py:N:    return check_route(route_N)\n",
    ];
    for args in [&[][..], &flags[..]] {
        let (upstream, received) =
            spawn_echo_upstream_for(samples.len() * if args.is_empty() { 2 } else { 4 });
        let proxy = ProxyProcess::start_with_env(
            &format!("http://{upstream}"),
            args,
            &[("TOKENFOLD_POLICY_DEADLINE_MS", "1000")],
        );
        for sample in samples {
            let text: String = (0..150)
                .map(|n| sample.replace('N', &n.to_string()))
                .collect();
            for (route, request, path) in tool_result_requests(&text) {
                let wire = serde_json::to_vec(&request).unwrap();
                let response = ureq::post(proxy.url(route))
                    .header("Content-Type", "application/json")
                    .send(wire.as_slice())
                    .unwrap();
                assert_eq!(body_text(response), r#"{"echo":true}"#);
                let sent = received.lock().unwrap();
                if args.is_empty() {
                    assert_eq!(*sent, wire);
                    continue;
                }
                let mut restored: Value = serde_json::from_slice(&sent).unwrap();
                let output = restored.pointer_mut(path).unwrap();
                let folded = output.as_str().unwrap();
                assert!(folded.len() < text.len(), "{route}: {sample}");
                *output = String::from_utf8(decode(folded.as_bytes(), DecodeFormat::Text).unwrap())
                    .unwrap()
                    .into();
                assert_eq!(serde_json::to_vec(&restored).unwrap(), wire);

                // Appending a short, incompressible result must not undo earlier folds.
                let prefix = sent.strip_suffix(b"]}").unwrap().to_vec();
                drop(sent);
                let suffix = if route == "/v1/messages" {
                    br#",{"role":"assistant","content":[{"type":"tool_use","id":"c2","name":"Bash","input":{}}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"c2","content":"def distance(a, b):\n    return abs(b - a)\n"}]}]}"#.as_slice()
                } else {
                    br#",{"type":"function_call","call_id":"c2","name":"shell_command","arguments":"{}"},{"type":"function_call_output","call_id":"c2","output":"def distance(a, b):\n    return abs(b - a)\n"}]}"#.as_slice()
                };
                let next = [wire.strip_suffix(b"]}").unwrap(), suffix].concat();
                let response = ureq::post(proxy.url(route))
                    .header("Content-Type", "application/json")
                    .send(next.as_slice())
                    .unwrap();
                assert_eq!(body_text(response), r#"{"echo":true}"#);
                assert_eq!(
                    received.lock().unwrap().as_slice(),
                    [prefix.as_slice(), suffix].concat(),
                    "{route}"
                );
            }
        }
    }
}

#[test]
fn dense_counts_and_explicit_folds_restore_both_tool_routes() {
    let flags = [
        "--representation",
        "folded",
        "--compressors",
        "line_runs",
        "--experimental-line-runs",
        "--disable",
        "line_runs",
    ];
    let mut both = flags;
    both[3] = "line_runs,path_fold";
    both[6] = "path_fold";
    let mut neither = both;
    neither[6] = "native_folds";
    let text = "INFO file=src/jobs/reader.rs status=retry\n".repeat(24);
    let paths: String = (0..24)
        .map(|i| format!("src/jobs/worker/handlers/reader_{i}.rs\n"))
        .collect();
    let mut full = flags;
    full[3] = "terminal_cleanup,line_runs,path_fold";
    full[6] = "terminal_cleanup";
    let styled: String = (0..40)
        .map(|i| format!("\x1b[1m\x1b[91merror\x1b[0m: invalid symbol {i}\r\n"))
        .collect();
    let unsupported = "\x1b[2Jrefresh output\n".repeat(24);
    let bar = "━".repeat(40);
    let rich = format!("  \x1b[90m{bar}\x1b[0m \x1b[32m");
    let pip = format!("Collecting fern\n\x1b[?25l{rich}0.0/25.4 kB\x1b[0m \x1b[31m?\x1b[0m eta \x1b[36m-:--:--\x1b[0m\r\x1b[2K{rich}25.4/25.4 kB\x1b[0m \x1b[31m1.7 MB/s\x1b[0m eta \x1b[36m0:00:00\x1b[0m\n\x1b[?25hInstalled fern\n").repeat(3);
    let rust = (20..26).map(|n| format!("\x1b[1m\x1b[91merror[E0425]\x1b[0m\x1b[1m: missing value\x1b[0m\n  \x1b[1m\x1b[94m--> \x1b[0msrc/cart.rs:{n}:7\n   \x1b[1m\x1b[94m|\x1b[0m\n\x1b[1m\x1b[94m{n}\x1b[0m \x1b[1m\x1b[94m|\x1b[0m     let x = price;\n   \x1b[1m\x1b[94m|\x1b[0m             \x1b[1m\x1b[91m^^^^^\x1b[0m\n")).collect::<String>();
    let dense: String = (0..3)
        .flat_map(|i| (0..8).map(move |j| format!("src/services/worker{i}/tasks/fetch_{j}.rs\n")))
        .collect();
    let mut progress = String::from("Packages: +120\n");
    for i in 1..=20 {
        progress.push_str(&format!(
            "\rProgress: resolved 120, reused {}, downloaded {}, added {}",
            i * 2,
            i * 4,
            i * 6
        ));
    }
    progress.push_str(", done\n");
    let other_theme = rust.replacen("[91m", "[93m", 1);
    let interrupted = pip.replacen("0.0/", "2.0/", 1);
    for (args, counts, braces, styles) in [
        (&[][..], true, false, false),
        (&["--disable", "line_runs"][..], false, false, false),
        (&["--disable", "native_folds"][..], false, false, false),
        (&flags[..4], false, false, false),
        (&flags[..5], true, false, false),
        (&flags[..], false, false, false),
        (&both[..4], false, false, false),
        (&both[..5], true, true, false),
        (&both[..], true, false, false),
        (&neither[..], false, false, false),
        (&full[..5], true, true, true),
        (&full[..], true, true, false),
    ] {
        let mut cases = vec![
            (text.as_str(), counts, "__tf_lines1__\nLine counts:\n24x "),
            (text.trim_end(), false, ""),
            (paths.as_str(), braces, "Paths (brace expansion v1):\n"),
            (styled.as_str(), styles, "__tf_sgr2__\n"),
            (unsupported.as_str(), false, ""),
        ];
        if args.is_empty() || args[0] == "--disable" {
            cases.push((
                pip.as_str(),
                args.is_empty(),
                tokenfold_core::transforms::pip::HEADER,
            ));
            cases.push((interrupted.as_str(), false, ""));
            cases.push((
                dense.as_str(),
                args.is_empty(),
                tokenfold_core::transforms::dense_paths::HEADER,
            ));
            cases.push((
                progress.as_str(),
                args.is_empty(),
                tokenfold_core::transforms::progress::HEADER,
            ));
            cases.push((
                rust.as_str(),
                args.is_empty(),
                "error[E0425]: missing value",
            ));
            cases.push((other_theme.as_str(), false, ""));
        }
        let (upstream, received) = spawn_echo_upstream_for(cases.len() * 2);
        let proxy = ProxyProcess::start_with_env(
            &format!("http://{upstream}"),
            args,
            &[("TOKENFOLD_POLICY_DEADLINE_MS", "1000")],
        );
        for (input, enabled, header) in cases {
            for (route, req, path) in tool_result_requests(input) {
                let wire = serde_json::to_vec(&req).unwrap();
                let response = ureq::post(proxy.url(route))
                    .header("Content-Type", "application/json")
                    .send(wire.as_slice())
                    .unwrap();
                assert_eq!(body_text(response), r#"{"echo":true}"#);
                let sent = received.lock().unwrap();
                if !enabled {
                    assert_eq!(*sent, wire);
                    continue;
                }
                let mut restored: serde_json::Value = serde_json::from_slice(&sent).unwrap();
                let item = restored.pointer_mut(path).unwrap();
                let frame = item.as_str().unwrap();
                assert!(frame.starts_with(header));
                assert!(sent.len() < wire.len());
                *item = String::from_utf8(
                    tokenfold_core::decode(frame.as_bytes(), tokenfold_core::DecodeFormat::Auto)
                        .unwrap(),
                )
                .unwrap()
                .into();
                assert_eq!(restored, req);
            }
        }
    }
}

#[test]
fn terminal_styles_require_explicit_lossless_recipe_and_restore_exactly() {
    use serde_json::Value;
    let recipe = "mixed_sections,log_field_fold,json_minify,json_field_fold,terminal_cleanup";
    let flags = [
        "--representation",
        "folded",
        "--compressors",
        recipe,
        "--disable",
        "terminal_cleanup",
    ];
    let text: String = (0..40)
        .map(|i| format!("\x1b[1m\x1b[91merror\x1b[0m: invalid symbol {i}\r\n"))
        .collect();
    let short: String = (0..40)
        .map(|i| format!("\x1b[1mwarning: missing key {}\x1b[0m\n", "x".repeat(i + 1)))
        .collect();
    let bar = "━".repeat(40);
    let progress: String = (0..16)
        .map(|i| format!("\x1b[90m{bar}\x1b[0m {i} MB\r\x1b[2K\x1b[90m{bar}\x1b[0m complete {i}\n"))
        .collect();
    for (args, enabled) in [
        (&flags[..4], true),
        (&flags[..], false),
        (
            &[
                "--representation",
                "folded",
                "--compressors",
                "mixed_sections,log_field_fold,json_minify,json_field_fold",
            ][..],
            false,
        ),
    ] {
        let (upstream, received) = spawn_echo_upstream_for(6);
        let proxy = ProxyProcess::start_with_env(
            &format!("http://{upstream}"),
            args,
            &[("TOKENFOLD_POLICY_DEADLINE_MS", "1000")],
        );
        for (input, header) in [
            (&text, "__tf_sgr1__\n"),
            (&short, "__tf_sgr2__\n"),
            (&progress, "__tf_nativefold1__\n"),
        ] {
            for (route, req, path) in tool_result_requests(input) {
                let wire = serde_json::to_vec(&req).unwrap();
                let response = ureq::post(proxy.url(route))
                    .header("Content-Type", "application/json")
                    .send(wire.as_slice())
                    .unwrap();
                assert_eq!(body_text(response), r#"{"echo":true}"#);
                let sent = received.lock().unwrap();
                let mut restored: Value = serde_json::from_slice(&sent).unwrap();
                let item = restored.pointer_mut(path).unwrap();
                let output = item.as_str().unwrap();
                assert_eq!(
                    output.starts_with(header),
                    enabled && input != &short,
                    "{route} {args:?}"
                );
                if output != input {
                    assert!(sent.len() < wire.len());
                    *item = String::from_utf8(
                        tokenfold_core::decode(
                            output.as_bytes(),
                            tokenfold_core::DecodeFormat::Auto,
                        )
                        .unwrap(),
                    )
                    .unwrap()
                    .into();
                }
                assert_eq!(restored, req);
            }
        }
    }
}

#[test]
fn recorded_agent_history_stays_byte_identical_across_proxy_restart() {
    for fixture in [
        include_str!("../../../tests/fixtures/agent-replay/claude.json"),
        include_str!("../../../tests/fixtures/agent-replay/codex.json"),
    ] {
        let fixture: serde_json::Value = serde_json::from_str(fixture).unwrap();
        let name = fixture["agent"].as_str().unwrap();
        let route = fixture["route"].as_str().unwrap();
        let history = fixture["history_key"].as_str().unwrap();
        let turns = fixture["appended"].as_array().unwrap();
        let mut request = fixture["envelope"].clone();
        let frozen = serde_json::to_vec(&request).unwrap();
        let frozen = frozen.strip_suffix(b"}").unwrap();
        request[history] = serde_json::json!([]);
        let (upstream, received) = spawn_echo_upstream_for(turns.len());
        let root = unique_temp_path("recorded_agent_replay");
        let path = root.join("commitments.json");
        let start = |representation| {
            ProxyProcess::start_with_env(
                &format!("http://{upstream}"),
                &[
                    "--workers",
                    "1",
                    "--retrieval-backend",
                    "memory",
                    "--observation-ledger-path",
                    path.to_str().unwrap(),
                    "--representation",
                    representation,
                ],
                &[("TOKENFOLD_POLICY_DEADLINE_MS", "1000")],
            )
        };
        let mut proxy = start("json");
        let mut previous = Vec::new();
        let mut previous_sent = Vec::new();
        for (index, turn) in turns.iter().enumerate() {
            assert!(!turn.as_array().unwrap().is_empty());
            request[history]
                .as_array_mut()
                .unwrap()
                .extend(turn.as_array().unwrap().iter().cloned());
            let wire = serde_json::to_vec(&request).unwrap();
            if index != 0 {
                assert!(
                    wire.starts_with(&previous),
                    "{name}: fixture must append a turn"
                );
            }
            if index == turns.len() - 1 {
                assert!(path.is_file(), "{name}: test requires an existing lineage");
                drop(proxy);
                proxy = start("folded");
            }
            let response = ureq::post(proxy.url(route))
                .header("Content-Type", "application/json")
                .header("Authorization", "Bearer synthetic-local-port")
                .send(wire.as_slice())
                .unwrap();
            assert_eq!(body_text(response), r#"{"echo":true}"#);
            let sent = received.lock().unwrap();
            assert!(sent.starts_with(frozen), "{name}: static prefix changed");
            assert!(
                sent.starts_with(&previous_sent),
                "{name}: prior wire changed during turn {index}"
            );
            if index >= turns.len() - 2 {
                assert!(sent.len() < wire.len(), "{name}: result did not shrink");
            }
            previous = wire.strip_suffix(b"]}").unwrap().to_vec();
            previous_sent = sent.strip_suffix(b"]}").unwrap().to_vec();
        }
        drop(proxy);
        std::fs::remove_file(path.with_extension("ledger-lock")).unwrap();
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

const CACHE_CANDIDATE: &str = r#"{
    "model": "claude-sonnet-4-6", "max_tokens": 128,
    "messages": [{"role":"user","content":"preserve  \/ this"}]
}"#;

#[test]
fn anthropic_cache_advisor_is_read_only_and_auto_cache_is_receipted() {
    for mode in ["default", "advisor", "observe", "auto"] {
        let flags: &[&str] = match mode {
            "default" => &[],
            "advisor" => &["--cache-advisor"],
            "observe" => &["--auto-cache-control", "--observe"],
            _ => &["--auto-cache-control"],
        };
        let (addr, received) = spawn_echo_upstream();
        let proxy = ProxyProcess::start_with_env(
            &format!("http://{addr}"),
            flags,
            &[("TOKENFOLD_POLICY_DEADLINE_MS", "1000")],
        );
        let response = ureq::post(proxy.url("/v1/messages"))
            .header("Content-Type", "application/json")
            .send(CACHE_CANDIDATE.as_bytes())
            .unwrap();
        let headers = response.headers();
        if mode == "advisor" {
            assert!(
                headers["x-tokenfold-cache-advice"]
                    .to_str()
                    .unwrap()
                    .starts_with("eligible")
            );
        } else if mode == "default" {
            assert!(headers.get("x-tokenfold-cache-advice").is_none());
        }
        let auto = mode == "auto";
        assert_eq!(
            headers
                .get("x-tokenfold-auto-cache-control")
                .map(|h| h.to_str().unwrap()),
            auto.then_some("ephemeral"),
            "{mode}"
        );
        assert_eq!(body_text(response), r#"{"echo":true}"#);
        let raw = String::from_utf8(received.lock().unwrap().clone()).unwrap();
        if auto {
            let prefix = CACHE_CANDIDATE.strip_suffix('}').unwrap();
            assert_eq!(
                raw,
                format!(r#"{prefix},"cache_control":{{"type":"ephemeral"}}}}"#)
            );
        } else {
            assert_eq!(raw, CACHE_CANDIDATE, "{mode}");
        }
        let events = wait_for_events(&proxy, 1);
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0]
                .policy_revision
                .as_deref()
                .is_some_and(|r| r.contains("anthropic_auto_cache@1")),
            auto,
            "{mode}"
        );
    }
}

#[test]
fn ledger_distinguishes_policy_edits_from_unmodified_control_turns() {
    for (flags, changed) in [
        (&["--auto-cache-control"][..], true),
        (&["--output-steering", "2"], true),
        (&["--output-steering", "2", "--output-holdout", "1"], false),
    ] {
        let root = unique_temp_path("policy_ledger");
        std::fs::create_dir_all(&root).unwrap();
        let receipts = root.join("receipts");
        std::fs::create_dir(&receipts).unwrap();
        let mut flags = flags.to_vec();
        flags.extend(["--receipts-dir", receipts.to_str().unwrap()]);
        let ledger = root.join("ledger.db");
        let (addr, received) = spawn_echo_upstream();
        let proxy = ProxyProcess::start_with_env(
            &format!("http://{addr}"),
            &flags,
            &[
                ("TOKENFOLD_DATA_DIR", root.to_str().unwrap()),
                ("TOKENFOLD_ANALYTICS_ENABLED", "true"),
                ("TOKENFOLD_ANALYTICS_LEDGER_DB", ledger.to_str().unwrap()),
            ],
        );
        let response = ureq::post(proxy.url("/v1/messages"))
            .header("Content-Type", "application/json")
            .header("X-TokenFold-Session-Id", "policy-only")
            .send(CACHE_CANDIDATE.as_bytes())
            .unwrap();
        let headers = response.headers().clone();
        assert_eq!(body_text(response), r#"{"echo":true}"#);
        assert_eq!(
            *received.lock().unwrap() != CACHE_CANDIDATE.as_bytes(),
            changed
        );
        let events = wait_for_events(&proxy, 1);
        assert_eq!(events.len(), 1);
        let revision = events[0].policy_revision.as_deref().unwrap();
        let cached = flags.contains(&"--auto-cache-control");
        assert_eq!(revision.contains("anthropic_auto_cache@1"), cached);
        assert_eq!(
            revision.contains("output_steering:"),
            flags.contains(&"--output-steering")
        );
        assert_eq!(
            headers.contains_key("x-tokenfold-receipt-id"),
            changed,
            "{flags:?}"
        );
        if changed {
            let id = headers["x-tokenfold-receipt-id"].to_str().unwrap();
            let raw = wait_for_receipt(&receipts.join(format!("{id}.receipt.json")));
            tokenfold_core::proxy_receipt::read_verified(raw.as_bytes()).unwrap();
            let receipt: serde_json::Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(
                receipt["fidelity"],
                if cached { "lossless" } else { "lossy" }
            );
            assert_eq!(receipt["saved_tokens"], 0);
            assert_eq!(
                receipt["feature_digest"],
                headers["x-tokenfold-feature-digest"].to_str().unwrap()
            );
        }
        let row: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&ledger).unwrap()).unwrap();
        assert_eq!(
            row["status"],
            if changed { "compressed" } else { "passthrough" },
            "{flags:?}"
        );
        assert_eq!(row["saved_tokens"], 0);
        drop(proxy);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn anthropic_auto_cache_preserves_protected_ambiguous_and_unsupported_requests() {
    let cases = [
        ("bypass", CACHE_CANDIDATE.to_owned()),
        ("signature", CACHE_CANDIDATE.to_owned()),
        ("chat", CACHE_CANDIDATE.to_owned()),
        ("count", CACHE_CANDIDATE.to_owned()),
        ("unknown", CACHE_CANDIDATE.replace("claude-sonnet-4-6", "unknown")),
        ("ambiguous", CACHE_CANDIDATE.replacen('{', r#"{"max_tokens":64,"#, 1)),
        ("null", CACHE_CANDIDATE.replacen('{', r#"{"cache_control":null,"#, 1)),
        ("existing", CACHE_CANDIDATE.replacen('{', r#"{"cache_control":{"type":"ephemeral","ttl":"1h"},"#, 1)),
        ("nested", CACHE_CANDIDATE.replacen('{', r#"{"system":[{"type":"text","text":"fixed","cache_control":{"type":"ephemeral"}}],"#, 1)),
    ];
    let (addr, received) = spawn_echo_upstream_for(cases.len());
    let proxy = ProxyProcess::start(&format!("http://{addr}"), &["--auto-cache-control"]);
    let client: ureq::Agent = ureq::Agent::config_builder().proxy(None).build().into();
    for (case, wire) in cases {
        let path = match case {
            "chat" => "/v1/chat/completions",
            "count" => "/v1/messages/count_tokens",
            _ => "/v1/messages",
        };
        let request = client
            .post(proxy.url(path))
            .header("Content-Type", "application/json");
        let request = match case {
            "bypass" => request.header("X-TokenFold-Bypass", "true"),
            "signature" => request.header("Signature", "fixture"),
            _ => request,
        };
        let response = request.send(wire.as_bytes()).unwrap();
        assert!(
            response
                .headers()
                .get("x-tokenfold-auto-cache-control")
                .is_none(),
            "{case}"
        );
        assert_eq!(body_text(response), r#"{"echo":true}"#);
        assert_eq!(
            received.lock().unwrap().as_slice(),
            wire.as_bytes(),
            "{case}"
        );
    }
}

#[test]
fn anthropic_cache_layout_warnings_never_change_forwarding() {
    const LAYOUT: &str = "warning: invalid Anthropic cache_control layout: ";
    const DRIFT: &str = "warning: Anthropic cache prefix drift: ";
    let good = r#"{
        "tools": [{"name":"lookup","input_schema":{"type":"object","cache_control":{"type":"test data"}},"cache_control":{"type":"ephemeral","ttl":"1h"}}],
        "system": [{"type":"text","text":"keep \/ intact","cache_control":{"type":"ephemeral","ttl":"5m"}}],
        "messages": [{"role":"user","content":"hello"}]
    }"#;
    let invalid_order = good
        .replace("\"1h\"", "\"swap\"")
        .replace("\"5m\"", "\"1h\"")
        .replace("\"swap\"", "\"5m\"");
    let invalid_marker = good.replace("\"1h\"", "\"private-layout-check-canary\"");
    let ambiguous_marker = good.replace(
        "\"ttl\":\"1h\"",
        "\"ttl\":\"1h\",\"ttl\":\"private-layout-check-canary\"",
    );
    let dated_system = good.replace("keep \\/ intact", "private-system-canary: 2026-12-11");
    let dated_user = good.replace("hello", "private-system-canary: 2026-12-11");
    let dated_tool = good.replace(
        r#""content":"hello""#,
        r#""content":[{"type":"tool_result","tool_use_id":"fixture","content":"private-system-canary: 2026-12-11"}]"#,
    );
    let ambiguous_date = dated_system.replace(r#""type":"text""#, r#""type":"text","type":"text""#);
    let cases = [
        ("/v1/messages", good, None),
        (
            "/v1/messages",
            invalid_order.as_str(),
            Some((LAYOUT, "ttl_order")),
        ),
        (
            "/mounted/v1/messages/count_tokens",
            invalid_marker.as_str(),
            Some((LAYOUT, "invalid_marker")),
        ),
        ("/custom", invalid_order.as_str(), None),
        ("/v1/messages", ambiguous_marker.as_str(), None),
        (
            "/v1/messages",
            dated_system.as_str(),
            Some((DRIFT, "system_prompt_date")),
        ),
        ("/v1/messages", dated_user.as_str(), None),
        ("/v1/messages", dated_tool.as_str(), None),
        ("/v1/messages", ambiguous_date.as_str(), None),
        ("/custom", dated_system.as_str(), None),
    ];
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{}", upstream.server_addr()),
        &[],
        &[("TOKENFOLD_POLICY_DEADLINE_MS", "1000")],
    );
    let attempts = cases.len();
    let upstream_task = thread::spawn(move || {
        let mut seen = Vec::new();
        for _ in 0..attempts {
            let mut request = upstream
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .expect("one provider call per request");
            let mut wire = String::new();
            request.as_reader().read_to_string(&mut wire).unwrap();
            seen.push((request.url().to_owned(), wire));
            request
                .respond(Response::from_string("provider fixture").with_status_code(422))
                .unwrap();
        }
        assert!(
            upstream
                .recv_timeout(Duration::from_millis(100))
                .unwrap()
                .is_none()
        );
        seen
    });
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let mut warnings = Vec::new();
    for (index, (path, request, expected_warning)) in cases.into_iter().enumerate() {
        let response = client
            .post(proxy.url(path))
            .header("Content-Type", "application/json")
            .send(request.as_bytes())
            .unwrap();
        assert_eq!(response.status(), 422);
        assert_eq!(body_text(response), "provider fixture");
        assert_eq!(wait_for_events(&proxy, index + 1).len(), index + 1);
        warnings.extend(expected_warning);
        let stderr = proxy.stderr_snapshot();
        assert_eq!(
            stderr
                .lines()
                .filter_map(|line| {
                    [LAYOUT, DRIFT]
                        .into_iter()
                        .find_map(|label| line.strip_prefix(label).map(|reason| (label, reason)))
                })
                .collect::<Vec<_>>(),
            warnings,
            "{path} should only report its own invalid layout"
        );
        assert!(!stderr.contains("private-layout-check-canary"));
        assert!(!stderr.contains("private-system-canary"));
    }
    let expected = cases.map(|(path, request, _)| (path.to_owned(), request.to_owned()));
    assert_eq!(upstream_task.join().unwrap(), expected);
}

#[test]
fn anthropic_count_tokens_uses_generation_policy_without_publishing() {
    let fixtures: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/sdk-prepare/requests.json"
    ))
    .unwrap();
    let fixture = fixtures
        .iter()
        .find(|item| item["call"]["protocol"] == "anthropic_messages")
        .unwrap();
    let raw = fixture["call"]["request"].as_str().unwrap();
    let golden = fixture["expected"]["output"].as_str().unwrap();
    let count_body = |body: &str| body.replace(r#""max_tokens":256,"#, "");
    let baseline: serde_json::Value = serde_json::from_str(raw).unwrap();
    let original_result = baseline["messages"][1]["content"][0]["content"][0]["text"]
        .as_str()
        .unwrap();

    for observations in [true, false] {
        let root = unique_temp_path("count-tokens-parity");
        let path = root.join("commitments.json");
        let store_path = root.join("originals");
        std::fs::create_dir_all(&root).unwrap();
        let ledger = tokenfold_adapters::session::SessionLedger::open_persistent(
            &path,
            Duration::from_secs(3600),
            128,
        )
        .unwrap();
        ledger.commit(Some("prior"), &[original_result.to_owned()], Instant::now());
        drop(ledger);
        let initial = std::fs::read(&path).unwrap();

        let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let addr = upstream.server_addr().to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        let request_count = if observations { 4 } else { 2 };
        let upstream_worker = thread::spawn(move || {
            for _ in 0..request_count {
                let mut request = upstream
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap()
                    .unwrap();
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                let target = request.url().to_owned();
                let input: serde_json::Value = serde_json::from_str(&body).unwrap();
                let messages = serde_json::to_vec(&input["messages"]).unwrap();
                let tokens =
                    tokenfold_core::token_estimator::configured_estimator().count_bytes(&messages);
                let reply = if target.ends_with("/count_tokens") {
                    serde_json::json!({"input_tokens":tokens})
                } else {
                    serde_json::json!({"usage":{"input_tokens":tokens,"output_tokens":1}})
                };
                tx.send((target, body)).unwrap();
                request
                    .respond(Response::from_string(reply.to_string()).with_header(
                        Header::from_bytes("Content-Type", "application/json").unwrap(),
                    ))
                    .unwrap();
            }
        });
        let mut args = vec![
            "--workers",
            "1",
            "--retrieval-store-path",
            store_path.to_str().unwrap(),
        ];
        let base = if observations {
            args.extend([
                "--observations",
                "--observation-ledger-path",
                path.to_str().unwrap(),
            ]);
            "/gateway/v1/messages"
        } else {
            args.extend(LEGACY_ENVELOPE);
            "/v1/messages"
        };
        let count_route = format!("{base}/count_tokens");
        let proxy = ProxyProcess::start(&format!("http://{addr}"), &args);
        let post = |route: &str, body: &str, session: &str, store: bool| {
            let request = ureq::post(proxy.url(route))
                .header("Content-Type", "application/json")
                .header("X-TokenFold-Session-Id", session);
            let request = if store {
                request
                    .header("X-TokenFold-Store-Originals", "true")
                    .header("X-TokenFold-Retrieve-Store", "count-test")
            } else {
                request
            };
            let response = request.send(body.as_bytes()).unwrap();
            let digest = response.headers()["x-tokenfold-feature-digest"].clone();
            let reply: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
            let (actual_path, bytes) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(actual_path, route);
            (reply, bytes, digest)
        };
        let count_input = count_body(raw);
        let (counted, counted_bytes, count_digest) =
            post(&count_route, &count_input, "fresh", true);
        assert_eq!(std::fs::read(&path).unwrap(), initial);
        let store = tokenfold_core::retrieval_store::RetrievalStore::filesystem(&store_path);
        let hash = tokenfold_core::retrieval_store::hex_sha256(count_input.as_bytes());
        assert!(matches!(
            store.retrieve(&hash, "count-test"),
            tokenfold_core::retrieval_store::RetrievalOutcome::Missing
        ));
        let (generated, generated_bytes, generation_digest) = post(base, raw, "fresh", false);
        assert_eq!(count_digest, generation_digest);
        assert_ne!(generated_bytes, raw, "fixture must exercise a rewrite");
        if observations {
            assert_eq!(generated_bytes, golden);
            assert_eq!(counted_bytes, count_body(golden));
            let committed = std::fs::read(&path).unwrap();
            assert_ne!(committed, initial);
            let (recounted, replay_count, _) = post(&count_route, &count_body(raw), "prior", false);
            let (regenerated, replay_generation, _) = post(base, raw, "prior", false);
            assert_eq!(replay_count, count_body(raw));
            assert_eq!(replay_generation, raw);
            assert_eq!(
                recounted["input_tokens"],
                regenerated["usage"]["input_tokens"]
            );
            assert_eq!(std::fs::read(&path).unwrap(), committed);
        } else {
            assert_eq!(counted_bytes, count_body(&generated_bytes));
        }
        assert_eq!(counted["input_tokens"], generated["usage"]["input_tokens"]);
        let events = wait_for_events(&proxy, request_count);
        assert_eq!(events.len(), request_count);
        assert_eq!(events[0].completion, CompletionState::Completed);
        assert_eq!(events[0].usage_disposition, UsageDisposition::Absent);
        assert_eq!(events[0].provider_usage, None);
        assert_eq!(
            events[1].provider_usage.unwrap().prompt_tokens,
            counted["input_tokens"].as_u64().map(|n| n as usize)
        );
        upstream_worker.join().unwrap();
        drop(proxy);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn an_unactivated_route_never_consults_the_observation_adapter() {
    let (upstream_addr, received) = spawn_echo_upstream();
    // Observations enabled, but this route is not the one the adapter owns. The body is a valid
    // chat payload, so a body-sniffing implementation would have rewritten it -- which is exactly
    // the guess this gate exists to prevent.
    let proxy = ProxyProcess::start(
        &format!("http://{upstream_addr}"),
        &["--observations", "--representation", "folded"],
    );
    let raw_body = serde_json::to_vec(&chat_with_one_tool_result()).unwrap();

    let _ = ureq::post(proxy.url("/v1/mail/messages"))
        .header("Content-Type", "application/json")
        .send(&raw_body[..])
        .unwrap();

    assert_eq!(received.lock().unwrap().clone(), raw_body);
    // The adapter is not merely a no-op here, it is not called: a kept baseline would still be
    // explained on stderr, and its absence is what proves the route gate ran.
    let stderr = proxy.stderr_snapshot();
    assert!(
        !stderr.contains("observation kept baseline"),
        "the observation adapter ran on an unactivated route; stderr was:\n{stderr}"
    );
}

#[test]
fn legacy_envelope_forwarding_uses_the_route_without_reinterpreting_the_body() {
    let chat = r#"{ "model":"gpt-4o", "system":"an opaque extra field", "messages":[{ "role":"user", "content":"keep  this" }] }"#;
    let messages = r#"{ "model":"claude-sonnet-4-6", "max_tokens":64, "messages":[{ "role":"user", "content":"keep  this" }] }"#;
    let plain = r#"{ "model":"gpt-4o", "data":[1,2], "system":"not a message request" }"#;
    let key = "sk-TESTONLY0123456789abcdefghijkl";
    let responses = format!(
        r#"{{ "model":"gpt-4o", "input":"{key}", "previous_response_id":"resp_fixture" }}"#
    );
    let compact = |text: &str| {
        serde_json::from_str::<serde_json::Value>(text)
            .unwrap()
            .to_string()
    };
    let cases = [
        ("/v1/chat/completions", chat, compact(chat), Some(true)),
        (
            "/gateway/openai/chat/completions",
            chat,
            compact(chat),
            Some(true),
        ),
        (
            "/gateway/anthropic/v1/messages",
            messages,
            compact(messages),
            Some(false),
        ),
        ("/v1/custom-operation", chat, chat.into(), None),
        ("/v1/chat/completions", plain, plain.into(), None),
        (
            "/v1/responses",
            &responses,
            responses.replace(key, "[REDACTED:api_key]"),
            None,
        ),
    ];
    let (upstream, received) = spawn_echo_upstream_for(cases.len());
    let proxy = ProxyProcess::start(&format!("http://{upstream}"), LEGACY_ENVELOPE);
    for (index, (route, input, expected, exact)) in cases.into_iter().enumerate() {
        let response = ureq::post(proxy.url(route))
            .header("Content-Type", "application/json")
            .send(input.as_bytes())
            .unwrap();
        assert_eq!(body_text(response), r#"{"echo":true}"#);
        assert_eq!(
            std::str::from_utf8(&received.lock().unwrap()).unwrap(),
            expected,
            "{route}"
        );
        let events = wait_for_events(&proxy, index + 1);
        let actual = events[index].estimator.as_ref().map(|basis| basis.is_exact);
        assert_eq!(
            actual, exact,
            "{route} must not select a different provider from body fields"
        );
    }
}

#[test]
fn unrelated_routes_keep_non_chat_and_chat_shaped_json_byte_identical() {
    // A reserialization would lose the original escapes, format, and number spelling.
    let inventory = br#" {
        "sku": "\u0041\/17",
        "items": [ {"stock": 1.00e+02, "enabled": true}, null ]
    } "#;
    let chat_shaped = serde_json::to_vec_pretty(&serde_json::json!({
        "model": "gpt-4o-mini",
        "messages": [{"role": "user", "content": "hello"}],
        "unrelated": [1, 2, 3]
    }))
    .unwrap();
    let cases = [
        ("/v1/inventory", inventory.as_slice()),
        ("/v1/custom-operation", chat_shaped.as_slice()),
    ];
    let (upstream_addr, received) = spawn_echo_upstream_for(cases.len());
    let proxy = ProxyProcess::start(&format!("http://{upstream_addr}"), &[]);

    for (route, raw) in cases {
        let response = ureq::post(proxy.url(route))
            .header("Content-Type", "application/json")
            .send(raw)
            .unwrap();
        assert_eq!(response.status(), 200);
        assert!(!response.headers().contains_key("x-tokenfold-status"));
        assert_eq!(body_text(response), r#"{"echo":true}"#);
        assert_eq!(received.lock().unwrap().as_slice(), raw, "{route}");
    }
}

#[test]
fn unsigned_converse_reaches_only_the_configured_signing_gateway() {
    let gateway = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(
        &format!("http://{}", gateway.server_addr()),
        &["--stateless", "--no-env-proxy", "--no-compress"],
    );
    let route = "/model/synthetic.fixture-v1:0/converse";
    let body = br#" { "messages": [{"role":"user","content":[{"text":"\u0041"}]}] } "#;
    let received = thread::spawn(move || {
        let mut request = gateway
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(request.method(), &tiny_http::Method::Post);
        assert_eq!(request.url(), route);
        let mut auth = Vec::new();
        for header in request.headers() {
            let name = header.field.as_str().as_str().to_ascii_lowercase();
            assert!(!name.starts_with("x-tokenfold-") && !name.starts_with("x-amz-"));
            if name == "authorization" {
                auth.push(header.value.as_str());
            }
        }
        assert_eq!(auth, ["Bearer gateway-fixture"]);
        let mut raw = Vec::new();
        request.as_reader().read_to_end(&mut raw).unwrap();
        assert_eq!(raw, body);
        request
            .respond(Response::from_string("unsigned fixture"))
            .unwrap();
    });
    let response = ureq::post(proxy.url(route))
        .header("Content-Type", "application/json")
        .header("Authorization", "Bearer gateway-fixture")
        .header("X-TokenFold-Proxy-Token", "local-fixture")
        .send(body.as_slice())
        .unwrap();
    assert_eq!(body_text(response), "unsigned fixture");
    received.join().unwrap();
}

#[test]
fn unrelated_delete_keeps_json_body_byte_identical() {
    let raw = br#" { "sku": "\u0041\/17", "stock": 1.00e+02 } "#;
    let route = "/v1/inventory";
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let address = upstream.server_addr().to_string();
    let provider = thread::spawn(move || {
        let mut received = Vec::new();
        for _ in 0..2 {
            let mut request = upstream
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!(request.method(), &tiny_http::Method::Delete);
            assert_eq!(request.url(), route);
            let framed = request.headers().iter().any(|header| {
                header.field.equiv("Content-Length") || header.field.equiv("Transfer-Encoding")
            });
            let mut body = Vec::new();
            request.as_reader().read_to_end(&mut body).unwrap();
            received.push((framed, body));
            request.respond(Response::from_string("deleted")).unwrap();
        }
        received
    });
    let proxy = ProxyProcess::start(&format!("http://{address}"), &[]);
    let response = ureq::delete(proxy.url(route))
        .header("Content-Type", "application/json")
        .force_send_body()
        .send(raw.as_slice())
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(!response.headers().contains_key("x-tokenfold-status"));
    assert_eq!(body_text(response), "deleted");
    let response = ureq::delete(proxy.url(route)).call().unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(body_text(response), "deleted");
    assert_eq!(
        provider.join().unwrap(),
        [(true, raw.to_vec()), (false, Vec::new())]
    );
}

#[test]
fn unrelated_routes_can_redact_chat_shaped_json_without_minifying_it() {
    let key = "sk-proj-synthetic_passthrough_never_a_key";
    let raw = serde_json::to_string_pretty(&serde_json::json!({
        "model": "gpt-4o-mini",
        "messages": [{"role": "user", "content": key}],
        "unrelated": [1, 2, 3]
    }))
    .unwrap();
    let (upstream_addr, received) = spawn_echo_upstream();
    let proxy = ProxyProcess::start(&format!("http://{upstream_addr}"), &[]);

    let response = ureq::post(proxy.url("/v1/custom-operation"))
        .header("Content-Type", "application/json")
        .send(raw.as_bytes())
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(
        received.lock().unwrap().as_slice() == raw.replace(key, "[REDACTED:api_key]").as_bytes(),
        "expected the exact input except for the redaction"
    );
    assert_eq!(
        response.headers()["x-tokenfold-applied"],
        "secret_redaction"
    );
}

#[test]
fn a_kept_baseline_is_forwarded_and_explained() {
    let (upstream_addr, received) = spawn_echo_upstream();
    let proxy = ProxyProcess::start(&format!("http://{upstream_addr}"), &["--observations"]);
    // No tool result at all: nothing to compress, so the request is a normal one.
    let raw_body = serde_json::to_vec(&serde_json::json!({
        "model": "gpt-4",
        "messages": [{"role": "user", "content": "hello"}]
    }))
    .unwrap();

    let response = ureq::post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .send(&raw_body[..])
        .unwrap();
    assert_eq!(response.status(), 200);

    assert_eq!(response.headers()["x-tokenfold-status"], "passthrough");
    assert_eq!(
        response.headers()["x-tokenfold-skip-reason"],
        "no_eligible_result"
    );
    assert!(!response.headers().contains_key("x-tokenfold-savings-pct"));
    assert_eq!(received.lock().unwrap().clone(), raw_body);
    let stderr = proxy.stderr_snapshot();
    assert!(
        stderr.contains("observation kept baseline"),
        "a kept baseline must be explainable; stderr was:\n{stderr}"
    );
}

fn spawn_echo_upstream() -> (String, Arc<Mutex<Vec<u8>>>) {
    spawn_echo_upstream_for(1)
}

fn spawn_echo_upstream_for(requests: usize) -> (String, Arc<Mutex<Vec<u8>>>) {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let addr = server.server_addr().to_string();
    let received = Arc::new(Mutex::new(Vec::new()));
    let captured = received.clone();
    thread::spawn(move || {
        for _ in 0..requests {
            let Ok(Some(mut request)) = server.recv_timeout(Duration::from_secs(15)) else {
                break;
            };
            let mut body = Vec::new();
            let _ = request.as_reader().read_to_end(&mut body);
            *captured.lock().unwrap() = body;
            let response_body = serde_json::to_vec(&serde_json::json!({"echo": true})).unwrap();
            let mut headers = vec![Header::from_bytes("Content-Type", "application/json").unwrap()];
            for header in request.headers() {
                if header.field.equiv("Content-Encoding") {
                    headers.push(
                        Header::from_bytes("X-Echo-Content-Encoding", header.value.as_str())
                            .unwrap(),
                    );
                }
            }
            let _ = request.respond(Response::new(
                StatusCode(200),
                headers,
                std::io::Cursor::new(response_body.clone()),
                Some(response_body.len()),
                None,
            ));
        }
    });
    (addr, received)
}

#[test]
fn truncated_provider_json_is_forwarded_unchanged_and_explained() {
    let raw = b"{\r\n  \"model\": \"fixture\",\r\n  \"messages\": [{\"role\":\"tool\",\"content\":\"incomplete";
    for flags in [&[][..], LEGACY_ENVELOPE] {
        let (upstream_addr, received) = spawn_echo_upstream();
        let proxy = ProxyProcess::start(&format!("http://{upstream_addr}"), flags);
        let response = ureq::post(proxy.url("/v1/chat/completions"))
            .header("Content-Type", "Application/JSON; charset=utf-8")
            .send(raw.as_slice())
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(received.lock().unwrap().as_slice(), raw);
        assert_eq!(
            response.headers()["x-tokenfold-skip-reason"],
            "invalid_json"
        );
        assert!(!response.headers().contains_key("x-tokenfold-applied"));
        wait_for_events(&proxy, 1);
        assert!(proxy.stderr_snapshot().contains("warning: invalid JSON"));
    }
}

#[test]
fn expired_request_inspection_preserves_the_redaction_boundary() {
    const SECRET: &str = "sk-TESTONLY0123456789abcdefghijkl";
    let (upstream_addr, received) = spawn_echo_upstream_for(2);
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{upstream_addr}"),
        &["--max-compress-bytes", "2097152"],
        &[("TOKENFOLD_POLICY_DEADLINE_MS", "1")],
    );
    let opaque = "\"opaque status field 101 repeated fixture value\",\n".repeat(16_000);
    let body = |fields: &str| format!("{{\"opaque\":[\n{opaque}null],{fields}}}");

    for (route, fields, redact) in [
        (
            "/v1/chat/completions",
            format!(r#""model":"gpt-4o","messages":[{{"role":"user","content":"{SECRET}"}}]"#),
            true,
        ),
        ("/v1/models", format!(r#""data":"{SECRET}""#), false),
    ] {
        let raw = body(&fields);
        let expected = if redact {
            raw.replace(SECRET, "[REDACTED:api_key]")
        } else {
            raw.clone()
        };
        let response = ureq::post(proxy.url(route))
            .header("Content-Type", "application/json")
            .send(raw.as_bytes())
            .unwrap();
        assert_eq!(response.headers()["x-tokenfold-skip-reason"], "deadline");
        assert!(
            !response
                .headers()
                .contains_key("x-tokenfold-original-tokens")
        );
        assert_eq!(body_text(response), r#"{"echo":true}"#);
        assert_eq!(received.lock().unwrap().as_slice(), expected.as_bytes());
    }

    let events = wait_for_events(&proxy, 2);
    assert_eq!(events.len(), 2);
    for event in events {
        assert!(event.local_transform_micros.is_some());
        assert!(event.model.is_none());
        assert!(event.local_after_tokens.is_none());
    }

    let crosses_fields = body(
        r#""messages":[{"role":"user","content":"https://viewer:sample"},{"role":"user","content":"other@example.test"}]"#,
    );
    let blocked = ureq::post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .send(crosses_fields.as_bytes());
    assert!(matches!(blocked, Err(ureq::Error::StatusCode(500))));
}

#[test]
fn compression_deadline_forwards_a_redacted_baseline_on_both_provider_paths() {
    for flags in [LEGACY_ENVELOPE, &[][..]] {
        let (upstream_addr, received) = spawn_echo_upstream();
        let proxy = ProxyProcess::start_with_env(
            &format!("http://{upstream_addr}"),
            flags,
            &[("TOKENFOLD_POLICY_DEADLINE_MS", "0")],
        );
        let raw =
            br#"{ "messages": [{"role":"user","content":"sk-TESTONLY0123456789abcdefghijkl"}] }"#;
        let response = ureq::post(proxy.url("/v1/chat/completions"))
            .header("Content-Type", "application/json")
            .send(raw.as_slice())
            .unwrap();
        assert_eq!(response.headers()["x-tokenfold-skip-reason"], "deadline");
        assert_eq!(
            received.lock().unwrap().as_slice(),
            br#"{ "messages": [{"role":"user","content":"[REDACTED:api_key]"}] }"#
        );
        assert_eq!(body_text(response), r#"{"echo":true}"#);
        let events = wait_for_events(&proxy, 1);
        let [event] = events.as_slice() else {
            panic!("a deadline fallback must have exactly one measurement event");
        };
        assert!(
            event.local_transform_micros.is_some(),
            "{flags:?}: deadline fallback discarded its local timing"
        );
        let local = ureq::post(proxy.url("/v1/compress"))
            .header("Content-Type", "application/json")
            .send(br#"{"content":"{ \"foo\": 1 }"}"#.as_slice())
            .unwrap();
        assert_eq!(local.headers()["x-tokenfold-skip-reason"], "deadline");
        let crosses_fields = br#"{"messages":[{"role":"user","content":"https://viewer:sample"},{"role":"user","content":"other@example.test"}]}"#;
        let blocked = ureq::post(proxy.url("/v1/chat/completions"))
            .header("Content-Type", "application/json")
            .send(crosses_fields.as_slice());
        assert!(matches!(blocked, Err(ureq::Error::StatusCode(500))));
    }
}

#[test]
#[ignore = "warm release loopback timing; run on a controlled machine"]
fn warm_forwarding_compression_deadline_probe() {
    forwarding_compression_deadline_probe("/v1/chat/completions", false, None);
}

#[test]
#[ignore = "cold first-request release timing; run on a controlled machine"]
fn cold_forwarding_compression_deadline_probe() {
    let start = Instant::now();
    let estimator = tokenfold_core::pipeline::configured_estimator();
    eprintln!(
        "default estimator startup: {:?} ({})",
        start.elapsed(),
        estimator.info().backend
    );
    forwarding_compression_deadline_probe("/v1/chat/completions", true, None);
}

#[test]
#[ignore = "cold configured-tokenizer release timing; run on a controlled machine"]
fn configured_tokenizer_forwarding_compression_deadline_probe() {
    let dir = unique_temp_path("deadline_configured_encoder");
    std::fs::create_dir(&dir).unwrap();
    let table = dir.join("models.toml");
    std::fs::write(
        &table,
        r#"[models."deadline-alternate"]
provider = "openai"
tokenizer = "cl100k_base"
is_exact = true
context_tokens = 128000
max_output_tokens = 16384
"#,
    )
    .unwrap();
    forwarding_compression_deadline_probe(
        "/v1/chat/completions",
        true,
        Some(dir.to_str().unwrap()),
    );
    std::fs::remove_file(table).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[test]
#[ignore = "cold Anthropic release loopback timing; run on a controlled machine"]
fn anthropic_forwarding_compression_deadline_probe() {
    forwarding_compression_deadline_probe("/v1/messages", true, None);
}

fn forwarding_compression_deadline_probe(
    route: &str,
    first_request_only: bool,
    model_dir: Option<&str>,
) {
    const SECRET: &str = "sk-TESTONLY0123456789abcdefghijkl";
    const CEILING_MICROS: u64 = 27_500;
    let anthropic = route == "/v1/messages";
    let samples = if first_request_only { 1 } else { 4 };
    let mut over = Vec::new();
    for flags in [&[][..], LEGACY_ENVELOPE] {
        let cases = if model_dir.is_some() || anthropic {
            &[(1300, true)][..]
        } else {
            &[(128, false), (1400, false), (1300, true)][..]
        };
        for &(count, varied) in cases {
            let (upstream, received) = spawn_echo_upstream_for(samples);
            let start = Instant::now();
            let mut env = vec![("TOKENFOLD_POLICY_DEADLINE_MS", "25")];
            if let Some(dir) = model_dir {
                env.push(("TOKENFOLD_CONFIG_DIR", dir));
            }
            let proxy = ProxyProcess::start_with_env(&format!("http://{upstream}"), flags, &env);
            let startup = start.elapsed();
            let row = serde_json::json!({
                "id": 501,
                "status": "ready",
                "note": "The scheduler processed a complete inventory record."
            });
            let rows: Vec<_> = if varied {
                (0..count)
                    .map(|i| {
                        let site = ["Oslo", "東京", "São Paulo", "Sydney", "Zürich"][i % 5];
                        let detail = [
                            "verified manifests",
                            "awaited approval",
                            "retry scheduled",
                            "completed snapshot",
                            "checksum unchanged",
                            "released lock",
                            "validated input",
                        ][i / 5 % 7];
                        let queue = ["index", "search", "backup", "catalog", "notifications", "files"][i / 35 % 6];
                        let status = ["ready", "pending", "complete"][i % 3];
                        serde_json::json!({
                            "id": 500 + i,
                            "status": status,
                            "note": format!("At {site} the scheduler {detail} for the {queue} queue."),
                        })
                    })
                    .collect()
            } else {
                vec![row; count]
            };
            let tool_text = serde_json::to_string_pretty(&rows).unwrap();
            let request = if anthropic {
                serde_json::json!({
                    "model": "claude-sonnet-4-6", "max_tokens": 256,
                    "messages": [
                        {"role":"user", "content":SECRET},
                        {"role":"assistant", "content":[
                            {"type":"thinking", "thinking":"protected  text", "signature":"opaque/signature"},
                            {"type":"tool_use", "id":"toolu_deadline", "name":"queue", "input":{"page":1}}
                        ]},
                        {"role":"user", "content":[
                            {"type":"tool_result", "tool_use_id":"toolu_deadline", "content":[
                                {"type":"text", "text":tool_text}
                            ], "cache_control":{"type":"ephemeral"}}
                        ]}
                    ]
                })
            } else {
                let mut request = chat_with_one_tool_result();
                if model_dir.is_some() {
                    request["model"] = "deadline-alternate".into();
                }
                request["messages"][0]["content"] = SECRET.into();
                request["messages"][2]["content"] = tool_text.into();
                request
            };
            let raw = serde_json::to_string_pretty(&request).unwrap();
            assert!(raw.len() < 256 * 1024);
            let baseline = raw.replace(SECRET, "[REDACTED:api_key]");
            if !first_request_only && flags.is_empty() && count > 128 {
                let estimator = tokenfold_core::pipeline::configured_estimator();
                estimator.count_bytes(raw.as_bytes());
                let t = Instant::now();
                let parsed = serde_json::from_str::<serde_json::Value>(&raw).unwrap();
                let parse_us = t.elapsed().as_micros();
                let t = Instant::now();
                let before = estimator.count_bytes(raw.as_bytes());
                let count_us = t.elapsed().as_micros();
                let t = Instant::now();
                let after = estimator.count_bytes(baseline.as_bytes());
                let masked_us = t.elapsed().as_micros();
                let t = Instant::now();
                let masked =
                    tokenfold_core::pipeline::redact_safe_baseline(raw.as_bytes()).unwrap();
                let redact_us = t.elapsed().as_micros();
                assert!(parsed["messages"].is_array());
                assert_eq!(masked.bytes, baseline.as_bytes());
                eprintln!(
                    "large fixture varied={varied} diagnostic (µs): parse={parse_us}, count={count_us}, masked_count={masked_us}, redaction_with_proof={redact_us}; tokens={before}->{after}"
                );
            }
            let mut measured = Vec::new();
            for sample in 0..samples {
                let response = ureq::post(proxy.url(route))
                    .header("Content-Type", "application/json")
                    .send(raw.as_bytes())
                    .unwrap();
                let deadline = response
                    .headers()
                    .get("x-tokenfold-skip-reason")
                    .is_some_and(|reason| reason == "deadline");
                assert_eq!(body_text(response), r#"{"echo":true}"#);
                let sent = received.lock().unwrap();
                let sent = std::str::from_utf8(&sent).unwrap();
                assert!(!sent.contains(SECRET));
                assert!(sent.len() <= baseline.len());
                if deadline {
                    assert_eq!(sent, baseline);
                }
                if anthropic {
                    let forwarded: serde_json::Value = serde_json::from_str(sent).unwrap();
                    assert_eq!(forwarded["messages"][1], request["messages"][1]);
                    assert_eq!(
                        forwarded["messages"][2]["content"][0]["cache_control"],
                        request["messages"][2]["content"][0]["cache_control"]
                    );
                }
                let event_count = sample + 1;
                let events = wait_for_events(&proxy, event_count);
                let event = &events[event_count - 1];
                // A kept observation baseline has no report. A rewrite publishes only
                // byte estimates; the legacy envelope path reports the model tokenizer.
                if flags.is_empty() {
                    if sent == baseline {
                        assert!(event.estimator.is_none());
                        assert_eq!(event.local_before_tokens, None);
                        assert_eq!(event.local_after_tokens, None);
                    } else {
                        let basis = event.estimator.as_ref().unwrap();
                        assert_eq!(basis.backend, "heuristic");
                        assert!(!basis.is_exact);
                        assert_eq!(event.local_before_tokens, Some(raw.len().div_ceil(4)));
                        assert_eq!(event.local_after_tokens, Some(sent.len().div_ceil(4)));
                    }
                } else if anthropic || model_dir.is_some() {
                    let basis = event.estimator.as_ref().unwrap();
                    let model = if anthropic {
                        "o200k_base"
                    } else {
                        "cl100k_base"
                    };
                    assert_eq!(basis.model.as_deref(), Some(model));
                    assert_eq!(basis.is_exact, !anthropic);
                }
                let micros = event.local_transform_micros.unwrap();
                if first_request_only || sample != 0 {
                    measured.push(micros);
                    if micros > CEILING_MICROS {
                        over.push((route, flags, raw.len(), micros));
                    }
                }
            }
            eprintln!(
                "{route} {flags:?}, {} bytes, varied={varied}, alternate={}, startup {startup:?}, local micros: {measured:?}",
                raw.len(),
                model_dir.is_some()
            );
        }
    }
    assert!(over.is_empty(), "exceeded 25 ms + 10%: {over:?}");
}

#[test]
fn size_thresholds_apply_to_proxy_local_and_observation_units() {
    let config = unique_temp_path("proxy_size_thresholds").with_extension("toml");
    std::fs::write(&config, "[policy]\nmin_unit_tokens = 10000\n").unwrap();
    let (upstream, received) = spawn_echo_upstream();
    let proxy = ProxyProcess::start(
        &format!("http://{upstream}"),
        &[
            "--config",
            config.to_str().unwrap(),
            "--observations",
            "--representation",
            "folded",
            "--workers",
            "1",
        ],
    );
    std::fs::remove_file(config).unwrap();
    let plain = r#"{ "items": [1, 2] }"#;
    let mut response = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .send(serde_json::json!({"content":plain}).to_string().as_bytes())
        .unwrap();
    let local: serde_json::Value =
        serde_json::from_str(&response.body_mut().read_to_string().unwrap()).unwrap();
    assert_eq!(local["content"], plain);
    let fixture = chat_with_one_tool_result().to_string();
    let response = ureq::post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .send(fixture.as_bytes())
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(received.lock().unwrap().as_slice(), fixture.as_bytes());
}

#[test]
fn frozen_host_prefix_keeps_full_parallel_batch_on_forward_and_local_routes() {
    use serde_json::{Value, json};

    let config = unique_temp_path("proxy_frozen_prefix").with_extension("toml");
    std::fs::write(
        &config,
        "[policy]\nfrozen_prefix_messages = 3\ncompress_system = true\n",
    )
    .unwrap();
    let (upstream, received) = spawn_echo_upstream();
    let proxy = ProxyProcess::start(
        &format!("http://{upstream}"),
        &["--config", config.to_str().unwrap(), "--workers", "1"],
    );
    std::fs::remove_file(config).unwrap();
    let payload = r#"{
      "model":"gpt-4o",
      "messages": [
        { "role" : "system", "content": "{ \"cached\": [ 1, 2, 3 ] }" },
        { "role" : "assistant", "tool_calls": [
          {"id":"old-a","type":"function","function":{"name":"queue","arguments":"{ \"x\": 1e+02 }"}},
          {"id":"old-b","type":"function","function":{"name":"queue","arguments":"{}"}} ] },
        { "role" : "tool", "tool_call_id":"old-a", "content":"{ \"old\": [ 1, 2, 3 ] }" },
        { "role" : "tool", "tool_call_id":"old-b", "content":"{ \"other\": [ 4, 5, 6 ] }" },
        { "role" : "assistant", "tool_calls":[{"id":"fresh","type":"function","function":{"name":"queue","arguments":"{}"}}] },
        { "role" : "tool", "tool_call_id":"fresh", "content":"{ \"fresh\": [ 22, 44, 66 ] }" }
      ]
    }"#;
    let expected = payload.replace(
        r#"{ \"fresh\": [ 22, 44, 66 ] }"#,
        r#"{\"fresh\":[22,44,66]}"#,
    );
    let response = ureq::post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .send(payload.as_bytes())
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(
        received.lock().unwrap().as_slice() == expected.as_bytes(),
        "only the fresh result may change"
    );

    let response = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .send(
            json!({"content":payload,"format":"openai_json","frozen_prefix_messages":1})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    let reply: Value = serde_json::from_str(&body_text(response)).unwrap();
    assert_eq!(reply["content"], expected);
    assert_eq!(reply["report"]["units"].as_array().unwrap().len(), 1);
    assert_eq!(reply["report"]["units"][0]["path"], "/messages/5/content");

    let secret = "sk-proj-synthetic_frozen_prefix_never_a_key";
    let with_secret = payload.replace("cached", secret);
    let response = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .send(
            json!({"content":with_secret,"format":"openai_json"})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    let masked: Value = serde_json::from_str(&body_text(response)).unwrap();
    assert_eq!(
        masked["content"],
        expected.replace("cached", "[REDACTED:api_key]")
    );
}

#[test]
fn protection_pack_matches_kind_and_tool_and_rejects_a_changed_file() {
    use tokenfold_core::retrieval_store::hex_sha256;

    let pack = unique_temp_path("private_protection_pack").with_extension("toml");
    let config = unique_temp_path("proxy_protection_policy").with_extension("toml");
    let (addr, received) = spawn_echo_upstream_for(4);
    let upstream = format!("http://{addr}");
    let mut digests = Vec::new();
    for kind in ["json_text", "build_log"] {
        let rules = format!("version = 1\n[[protect]]\nkind = '{kind}'\ntool = 'search'\n");
        std::fs::write(&pack, &rules).unwrap();
        std::fs::write(
            &config,
            format!(
                "[policy.protection_pack]\npath = {}\nsha256 = '{}'\n",
                serde_json::to_string(&pack).unwrap(),
                hex_sha256(rules.as_bytes())
            ),
        )
        .unwrap();
        let proxy = ProxyProcess::start_with_env(
            &upstream,
            &[
                "--config",
                config.to_str().unwrap(),
                "--observations",
                "--representation",
                "folded",
            ],
            &[("TOKENFOLD_POLICY_DEADLINE_MS", "1000")],
        );
        let send = |tool: &str, protected: bool| {
            let mut fixture = chat_with_one_tool_result();
            fixture["messages"][1]["tool_calls"][0]["function"]["name"] = tool.into();
            fixture["messages"][1]["tool_calls"][0]["id"] = tool.into();
            fixture["messages"][2]["tool_call_id"] = tool.into();
            let body = serde_json::to_vec(&fixture).unwrap();
            let response = ureq::post(proxy.url("/v1/chat/completions"))
                .header("Content-Type", "application/json")
                .send(body.as_slice())
                .unwrap();
            let digest = response.headers()["x-tokenfold-feature-digest"].clone();
            assert_eq!(body_text(response), r#"{"echo":true}"#);
            let forwarded = received.lock().unwrap();
            if protected {
                assert_eq!(forwarded.as_slice(), body);
            } else {
                assert!(forwarded.len() < body.len(), "{kind}: {tool} should shrink");
            }
            digest
        };
        send("search", kind == "json_text");
        // Compare the same unprotected control, independent of a changed transform outcome.
        digests.push(send("queue_status", false));
    }
    assert_ne!(digests[0], digests[1]);

    // A valid rule with a different hash must stop startup, not silently drop protection.
    std::fs::write(
        &pack,
        "version = 1\n[[protect]]\nkind = '*'\ntool = 'private_tool'\n",
    )
    .unwrap();
    let output = Command::new(bin())
        .arg("--config")
        .arg(&config)
        .args([
            "--upstream",
            &upstream,
            "--bind",
            "127.0.0.1:0",
            "--idle-exit-secs",
            "1",
            "--stateless",
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(5), "{stderr}");
    assert!(!stderr.contains("listening on"));
    assert!(!stderr.contains("private_protection_pack") && !stderr.contains("private_tool"));
    std::fs::remove_file(pack).unwrap();
    std::fs::remove_file(config).unwrap();
}

#[test]
fn observation_tool_exclusions_merge_trusted_settings_with_defaults() {
    use serde_json::json;

    let config = unique_temp_path("proxy_tool_exclusions").with_extension("toml");
    std::fs::write(
        &config,
        "[policy]\nexclude_tools = [\"lookup\"]\n[policy.tools.lookup]\nskip = false\n\
         [policy.tools.search]\nskip = true\n[policy.tools.Read]\nskip = false\n",
    )
    .unwrap();
    let (upstream, received) = spawn_echo_upstream_for(4);
    let proxy = ProxyProcess::start(
        &format!("http://{upstream}"),
        &[
            "--config",
            config.to_str().unwrap(),
            "--observations",
            "--representation",
            "folded",
        ],
    );
    std::fs::remove_file(config).unwrap();

    for tool in ["queue_status", "lookup", "search", "Read"] {
        let mut fixture = chat_with_one_tool_result();
        fixture["messages"][1]["tool_calls"][0]["id"] = json!(tool);
        fixture["messages"][1]["tool_calls"][0]["function"]["name"] = json!(tool);
        fixture["messages"][2]["tool_call_id"] = json!(tool);
        let body = serde_json::to_vec(&fixture).unwrap();
        let response = ureq::post(proxy.url("/v1/chat/completions"))
            .header("Content-Type", "application/json")
            .send(body.as_slice())
            .unwrap();
        assert_eq!(response.status(), 200);
        let forwarded = received.lock().unwrap();
        if tool == "queue_status" {
            assert!(
                forwarded.len() < body.len(),
                "the allowed control must shrink"
            );
        } else {
            assert!(forwarded.as_slice() == body, "{tool} must remain inline");
        }
    }
}

#[test]
fn role_opt_ins_use_host_settings_on_the_existing_observation_route() {
    let config = unique_temp_path("proxy_role_opt_ins").with_extension("toml");
    std::fs::write(
        &config,
        "[policy]\ncompress_system = true\ncompress_user_messages = false\nmin_unit_tokens = 1\n",
    )
    .unwrap();
    let (upstream, received) = spawn_echo_upstream();
    let proxy = ProxyProcess::start(
        &format!("http://{upstream}"),
        &[
            "--config",
            config.to_str().unwrap(),
            "--observations",
            "--representation",
            "folded",
            "--workers",
            "1",
        ],
    );
    std::fs::remove_file(config).unwrap();
    let fixture = chat_with_one_tool_result();
    let content = fixture["messages"][2]["content"].as_str().unwrap();
    let payload = serde_json::to_string_pretty(&serde_json::json!({"messages":[
        {"role":"system","content":content},
        {"role":"user","content":content},
        {"role":"assistant","content":content}
    ]}))
    .unwrap();
    let response = ureq::post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .send(payload.as_bytes())
        .unwrap();
    assert_eq!(response.status(), 200);
    let forwarded = received.lock().unwrap();
    let decoded: serde_json::Value = serde_json::from_slice(&forwarded).unwrap();
    let replacement = decoded["messages"][0]["content"].as_str().unwrap();
    assert!(replacement.len() < content.len());
    let expected = payload.replacen(
        &serde_json::to_string(content).unwrap(),
        &serde_json::to_string(replacement).unwrap(),
        1,
    );
    assert_eq!(forwarded.as_slice(), expected.as_bytes());
}

#[test]
fn local_provider_units_return_role_receipts_from_proxy_compression_endpoint() {
    let config = unique_temp_path("proxy_local_role_units").with_extension("toml");
    std::fs::write(&config, "[policy]\ncompress_system = true\n").unwrap();
    let proxy = ProxyProcess::start(
        "http://127.0.0.1:1",
        &["--config", config.to_str().unwrap(), "--workers", "1"],
    );
    std::fs::remove_file(config).unwrap();
    let fixture = chat_with_one_tool_result();
    let unit = fixture["messages"][2]["content"].as_str().unwrap();
    let payload = serde_json::to_string_pretty(&serde_json::json!({"messages":[
        {"role":"system","content":unit},{"role":"user","content":"leave/escaped"}
    ]}))
    .unwrap()
    .replace("leave/escaped", r"leave\/escaped");
    let mut response = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .send(
            serde_json::json!({"content":payload,"representation":"folded"})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    let rsp: serde_json::Value =
        serde_json::from_str(&response.body_mut().read_to_string().unwrap()).unwrap();
    let returned = rsp["content"].as_str().unwrap();
    let parsed: serde_json::Value = serde_json::from_str(returned).unwrap();
    let replacement = parsed["messages"][0]["content"].as_str().unwrap();
    assert!(replacement.len() < unit.len());
    assert_eq!(
        returned,
        payload.replacen(
            &serde_json::to_string(unit).unwrap(),
            &serde_json::to_string(replacement).unwrap(),
            1,
        )
    );
    assert_eq!(rsp["report"]["units"][0]["path"], "/messages/0/content");
    assert_eq!(
        rsp["report"]["compressed_tokens"].as_u64().unwrap() as usize,
        tokenfold_core::pipeline::configured_estimator().count_bytes(returned.as_bytes())
    );
}

#[test]
fn local_compress_defaults_to_json_and_accepts_explicit_column_folding() {
    let proxy = ProxyProcess::start("http://127.0.0.1:1", &[]);
    let fixture = chat_with_one_tool_result();
    let content = fixture["messages"][2]["content"].as_str().unwrap();
    for explicit in [false, true] {
        let mut body = serde_json::json!({"content":content});
        if explicit {
            body["representation"] = serde_json::json!("folded");
        }
        let response = ureq::post(proxy.url("/v1/compress"))
            .header("Content-Type", "application/json")
            .send(body.to_string().as_bytes())
            .unwrap();
        let result: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
        let returned = result["content"].as_str().unwrap();
        if explicit {
            assert!(returned.contains("__tf_cols__") && !returned.contains("__tf_dict__"));
            assert_eq!(
                tokenfold_core::decode(returned.as_bytes(), tokenfold_core::DecodeFormat::Json)
                    .unwrap(),
                content.as_bytes()
            );
        } else {
            assert_eq!(returned, content);
        }
    }
}

#[test]
fn untrusted_fidelity_is_refused_by_the_proxy() {
    let proxy = ProxyProcess::start("http://127.0.0.1:1", &[]);
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let body = serde_json::json!({
        "content":"{\"rows\":[0,1,2,3,4,5,6,7,8,9]}",
        "fidelity":"lossy","allow_unrecoverable":true,"target_tokens":2
    })
    .to_string();
    let response = client
        .post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .send(body.as_bytes())
        .unwrap();
    assert_eq!(response.status(), 422);
    let reply: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
    assert!(reply.get("content").is_none());
    assert!(reply["error"].as_str().unwrap().contains("unrecoverable"));
}

#[test]
fn proxy_retrieval_shares_memory_originals_across_requests() {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(
        &format!("http://{}", upstream.server_addr()),
        &[
            LEGACY_ENVELOPE,
            &["--retrieval-backend", "memory", "--workers", "2"],
        ]
        .concat(),
    );
    let original = r#"{"rows":[1,2,3],"note":"shared retrieval original"}"#;
    let request = serde_json::json!({"content":original}).to_string();
    let compressed = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Store-Originals", "true")
        .send(request.as_bytes())
        .unwrap();
    let output: serde_json::Value = serde_json::from_str(&body_text(compressed)).unwrap();
    assert_eq!(output["report"]["retrieval"]["marker_count"], 1);
    let hash = tokenfold_core::retrieval_store::hex_sha256(original.as_bytes());
    let response = ureq::get(proxy.url(&format!("/v1/retrieve/{hash}")))
        .call()
        .unwrap();
    let found: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
    assert_eq!(found["content"], original);
    let response = ureq::post(proxy.url("/v1/retrieve"))
        .header("Content-Type", "application/json")
        .send(serde_json::json!({"hash":hash}).to_string().as_bytes())
        .unwrap();
    let found: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
    assert_eq!(found["content"], original);

    let provider =
        r#"{"model":"gpt-4o","messages":[{"role":"user","content":"provider memory evidence"}]}"#;
    let upstream_reply = thread::spawn(move || {
        let request = upstream
            .recv_timeout(Duration::from_secs(4))
            .unwrap()
            .unwrap();
        assert!(
            !request
                .headers()
                .iter()
                .any(|header| header.field.equiv("X-TokenFold-Store-Originals"))
        );
        request.respond(Response::from_string("{}")).unwrap();
    });
    let response = ureq::post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Store-Originals", "true")
        .send(provider.as_bytes())
        .unwrap();
    assert_eq!(response.status(), 200);
    upstream_reply.join().unwrap();
    let hash = tokenfold_core::retrieval_store::hex_sha256(provider.as_bytes());
    let response = ureq::get(proxy.url(&format!("/v1/retrieve/{hash}")))
        .call()
        .unwrap();
    let found: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
    assert_eq!(found["content"], provider);
}

#[test]
fn proxy_retrieval_ttl_uses_only_trusted_host_settings() {
    let root = unique_temp_path("proxy_retrieval_ttl");
    std::fs::create_dir(&root).unwrap();
    let config = root.join("proxy.toml");
    let store = root.join("evidence");
    let original = r#"{"rows":[1,2,3],"note":"quick ttl receipt"}"#;
    std::fs::write(
        &config,
        format!(
            "[retrieval]\nttl_seconds = 90\nmax_store_bytes = {}\nstore_path = {:?}\n",
            original.len(),
            store.to_string_lossy().replace('\\', "/"),
        ),
    )
    .unwrap();
    let proxy = ProxyProcess::start_with_env(
        "http://127.0.0.1:1",
        &[
            "--config",
            config.to_str().unwrap(),
            "--retrieval-ttl-secs",
            "300",
            "--retrieval-gc-interval-secs",
            "0",
        ],
        &[("TOKENFOLD_RETRIEVAL_TTL_SECONDS", "120")],
    );
    let request = serde_json::json!({"content":original,"retrieval_ttl_secs":0}).to_string();
    let response = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Store-Originals", "true")
        .header("X-TokenFold-Retrieval-Ttl-Secs", "0")
        .send(request.as_bytes())
        .unwrap();
    let output: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
    assert_eq!(output["report"]["retrieval"]["ttl_seconds"], 300);
    let hash = tokenfold_core::retrieval_store::hex_sha256(original.as_bytes());
    let metadata: serde_json::Value = serde_json::from_slice(
        &std::fs::read(store.join("default").join(format!("{hash}.meta.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(metadata["ttl_seconds"], 300);
    let overflow = r#"{"note":"this distinct original would exceed the quota"}"#;
    let response = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Store-Originals", "true")
        .send(
            serde_json::json!({"content":overflow})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    let output: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
    assert_eq!(output["content"], overflow);
    assert_eq!(output["report"]["retrieval"]["persisted_original_bytes"], 0);
    assert_eq!(
        output["report"]["retrieval"]["skipped_original_bytes"],
        overflow.len()
    );
    drop(proxy);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn proxy_retrieval_rejects_relative_host_discovery_as_project_config() {
    let root = unique_temp_path("proxy_project_retention");
    std::fs::create_dir_all(root.join("tokenfold")).unwrap();
    for file in ["tokenfold.toml", "tokenfold/config.toml", ".tokenfoldrc"] {
        std::fs::write(root.join(file), "[retrieval]\nttl_seconds = 0\n").unwrap();
    }
    let proxy = ProxyProcess::start_in_dir(
        "http://127.0.0.1:1",
        &["--retrieval-backend", "memory", "--workers", "1"],
        &[
            ("XDG_CONFIG_HOME", "."),
            ("HOME", "."),
            ("USERPROFILE", "."),
        ],
        Some(&root),
    );
    let response = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Store-Originals", "true")
        .send(br#"{"content":"independent of worktree settings"}"#.as_slice())
        .unwrap();
    let output: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
    assert_eq!(
        output["report"]["retrieval"]["ttl_seconds"],
        tokenfold_core::retrieval_store::DEFAULT_TTL_SECONDS
    );
    drop(proxy);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn proxy_shared_roots_choose_trusted_config_and_persist_originals_under_data_dir() {
    let root = unique_temp_path("proxy_shared_roots");
    let config = root.join("host");
    let data = root.join("data");
    let xdg = root.join("xdg");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::create_dir_all(xdg.join("tokenfold")).unwrap();
    std::fs::write(
        config.join("config.toml"),
        "[retrieval]\nttl_seconds = 8000\n",
    )
    .unwrap();
    std::fs::write(
        xdg.join("tokenfold/config.toml"),
        "[retrieval]\nttl_seconds = 9000\n",
    )
    .unwrap();
    std::fs::write(
        root.join("tokenfold.toml"),
        "[retrieval]\nttl_seconds = 0\n",
    )
    .unwrap();
    let proxy = ProxyProcess::start_in_dir(
        "http://127.0.0.1:1",
        &["--workers", "1"],
        &[
            ("TOKENFOLD_CONFIG_DIR", config.to_str().unwrap()),
            ("TOKENFOLD_DATA_DIR", data.to_str().unwrap()),
            ("XDG_CONFIG_HOME", xdg.to_str().unwrap()),
            ("XDG_DATA_HOME", xdg.to_str().unwrap()),
        ],
        Some(&root),
    );
    let original = "an original requested for local retrieval";
    let response = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Store-Originals", "true")
        .send(
            serde_json::json!({"content":original})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    let report: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
    assert_eq!(report["report"]["retrieval"]["ttl_seconds"], 8000);
    let hash = tokenfold_core::retrieval_store::hex_sha256(original.as_bytes());
    let path = data.join("retrieve/default").join(format!("{hash}.bin"));
    assert_eq!(std::fs::read(path).unwrap(), original.as_bytes());
    assert!(!xdg.join("tokenfold/retrieve").exists());
    drop(proxy);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn proxy_retrieval_ignores_a_relative_implicit_data_directory() {
    let root = unique_temp_path("proxy_relative_data_root");
    let home = root.join("trusted-home");
    std::fs::create_dir_all(&home).unwrap();
    let proxy = ProxyProcess::start_in_dir(
        "http://127.0.0.1:1",
        &["--workers", "1"],
        &[("XDG_DATA_HOME", "."), ("HOME", home.to_str().unwrap())],
        Some(&root),
    );
    let original = "write outside the worktree data directory";
    let response = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Store-Originals", "true")
        .send(
            serde_json::json!({"content":original})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    let output: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
    assert_eq!(output["report"]["retrieval"]["marker_count"], 1);
    let hash = tokenfold_core::retrieval_store::hex_sha256(original.as_bytes());
    assert!(
        home.join(".local/share/tokenfold/retrieve/default")
            .join(format!("{hash}.bin"))
            .is_file()
    );
    assert!(!root.join("tokenfold/retrieve").exists());
    drop(proxy);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn proxy_retrieval_periodic_gc_removes_expired_bytes_but_not_active_leases() {
    use tokenfold_core::retrieval_store::RetrievalStore;
    let root = unique_temp_path("proxy_retrieval_gc");
    let store = RetrievalStore::filesystem(&root);
    let expired = store.store(b"expired output", "default", Some(0)).unwrap();
    let leased = store.store(b"leased output", "default", Some(0)).unwrap();
    store
        .acquire_lease(&leased.hash, "default", "test-holder", 60)
        .unwrap();
    let proxy = ProxyProcess::start(
        "http://127.0.0.1:1",
        &[
            "--retrieval-store-path",
            root.to_str().unwrap(),
            "--retrieval-gc-interval-secs",
            "1",
        ],
    );
    let expired_blob = root.join("default").join(format!("{}.bin", expired.hash));
    let until = Instant::now() + Duration::from_secs(8);
    while expired_blob.exists() && Instant::now() < until {
        thread::sleep(Duration::from_millis(40));
    }
    assert!(!expired_blob.exists(), "collector never ran");
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let expired = client
        .get(proxy.url(&format!("/v1/retrieve/{}", expired.hash)))
        .call()
        .unwrap();
    assert_eq!(expired.status(), 410);
    let leased = client
        .get(proxy.url(&format!("/v1/retrieve/{}", leased.hash)))
        .call()
        .unwrap();
    assert_eq!(leased.status(), 200);
    drop(proxy);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn proxy_retrieval_gc_can_be_disabled_and_failure_stays_off_request_path() {
    use tokenfold_core::retrieval_store::RetrievalStore;
    let root = unique_temp_path("proxy_retrieval_gc_isolation");
    let store = RetrievalStore::filesystem(&root);
    let expired = store
        .store(
            b"no background collection when disabled",
            "default",
            Some(0),
        )
        .unwrap();
    let blob = root.join("default").join(format!("{}.bin", expired.hash));
    let proxy = ProxyProcess::start(
        "http://127.0.0.1:1",
        &[
            "--workers",
            "1",
            "--retrieval-store-path",
            root.to_str().unwrap(),
            "--retrieval-gc-interval-secs",
            "0",
        ],
    );
    thread::sleep(Duration::from_millis(1150));
    assert!(blob.is_file());
    drop(proxy);

    let lock_path = root.join(".tokenfold.lock");
    std::fs::remove_file(&lock_path).unwrap();
    std::fs::create_dir(&lock_path).unwrap();
    let proxy = ProxyProcess::start(
        "http://127.0.0.1:1",
        &[
            "--workers",
            "1",
            "--retrieval-store-path",
            root.to_str().unwrap(),
            "--retrieval-gc-interval-secs",
            "1",
        ],
    );
    let until = Instant::now() + Duration::from_secs(8);
    let failure = "warning: retrieval store cleanup failed; will retry";
    while !proxy.stderr_snapshot().contains(failure) && Instant::now() < until {
        thread::sleep(Duration::from_millis(35));
    }
    let stderr = proxy.stderr_snapshot();
    assert!(stderr.contains(failure), "{stderr}");
    assert!(
        !stderr.contains(root.to_str().unwrap()),
        "keep the private path out of the diagnostic"
    );
    let health = ureq::get(proxy.url("/livez")).call().unwrap();
    assert_eq!(health.status(), 200);
    let compress = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .send(br#"{"content":"ordinary request without storage"}"#.as_slice())
        .unwrap();
    assert_eq!(compress.status(), 200);
    assert!(blob.is_file());
    drop(proxy);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn explicit_local_reversible_provider_stores_only_authorized_tool_rows() {
    use serde_json::{Value, json};

    let root = unique_temp_path("proxy_provider_unit_storage");
    let store = root.join("retrieve");
    let proxy = ProxyProcess::start_with_env(
        "http://127.0.0.1:1",
        &[
            "--retrieval-store-path",
            store.to_str().unwrap(),
            "--retrieval-ttl-secs",
            "86400",
            "--retrieval-gc-interval-secs",
            "0",
        ],
        &[("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "sdk")],
    );
    let rows = reversible_tool_rows();
    let [(_, unit_path, _, chat), ..] = reversible_provider_inputs(&rows);
    let mut chat: Value = serde_json::from_str(&chat).unwrap();
    chat["tools"] = json!([serde_json::from_str::<Value>(
        &tokenfold_adapters::sdk::retrieve_tool_json("openai_chat").unwrap(),
    )
    .unwrap()]);
    let raw = chat.to_string();
    let body =
        json!({"content":raw,"format":"openai_json","fidelity":"reversible","keep_ratio":0.4})
            .to_string();
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .into();
    let post = |consent: &str, namespace: &str| {
        client
            .post(proxy.url("/v1/compress"))
            .header("Content-Type", "application/json")
            .header("X-TokenFold-Store-Originals", consent)
            .header("X-TokenFold-Retrieve-Store", namespace)
            .send(body.as_bytes())
            .unwrap()
    };
    assert_eq!(post("false", "sdk").status(), 422);
    assert_eq!(post("true", "wrong").status(), 422);
    assert!(!store.exists());
    let admitted = post("true", "sdk");
    assert_eq!(admitted.status(), 200);
    let result: Value = serde_json::from_str(&body_text(admitted)).unwrap();
    assert_eq!(result["report"]["retrieval"]["store_namespace"], "sdk");
    assert_eq!(result["report"]["retrieval"]["ttl_seconds"], 86_400);
    let output: Value = serde_json::from_str(result["content"].as_str().unwrap()).unwrap();
    let marked = output.pointer(unit_path).unwrap().as_str().unwrap();
    assert!(marked.contains("$tf_ref"));
    let restored = tokenfold_core::sdk::restore_json(
        &json!({"text":marked,"store":{"data_dir":root,"namespace":"sdk"}}).to_string(),
    )
    .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&restored).unwrap()["output"],
        rows.to_string()
    );
    let raw_hash = tokenfold_core::retrieval_store::hex_sha256(raw.as_bytes());
    assert!(!store.join("sdk").join(format!("{raw_hash}.bin")).exists());
    drop(proxy);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reversible_proxy_fidelity_only_publishes_retrievable_markers_with_consent() {
    let root = unique_temp_path("proxy_reversible_fidelity");
    let receipts = root.join("receipts");
    std::fs::create_dir_all(&receipts).unwrap();
    let store = root.join("retrieve");
    let proxy = ProxyProcess::start_with_env(
        "http://127.0.0.1:1",
        &[
            "--receipts-dir",
            receipts.to_str().unwrap(),
            "--retrieval-store-path",
            store.to_str().unwrap(),
            "--retrieval-ttl-secs",
            "86400",
            "--retrieval-gc-interval-secs",
            "0",
        ],
        &[("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "default")],
    );
    let original = serde_json::json!({"rows":(0..12).map(|id|
        serde_json::json!({"id":id,"detail":"preserve this item in the trusted evidence store ".repeat(12)})
    ).collect::<Vec<_>>()});
    let body = serde_json::json!({
        "content":original.to_string(),"fidelity":"reversible","keep_ratio":0.3
    });
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        // Include durable row writes in the same window as the adjacent consent test.
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .into();
    for setting in [None, Some("false")] {
        let request = client
            .post(proxy.url("/v1/compress"))
            .header("Content-Type", "application/json");
        let request = match setting {
            Some(value) => request.header("X-TokenFold-Store-Originals", value),
            None => request,
        };
        let refused = request.send(body.to_string().as_bytes()).unwrap();
        assert_eq!(refused.status(), 422);
        body_text(refused);
        assert!(!store.exists(), "no storage without a positive opt-in");
    }
    let unauthorized = client
        .post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Store-Originals", "true")
        .header("X-TokenFold-Retrieve-Store", "other")
        .send(body.to_string().as_bytes())
        .unwrap();
    assert_eq!(unauthorized.status(), 422);
    body_text(unauthorized);
    assert!(
        !store.exists(),
        "do not emit markers the caller cannot retrieve"
    );
    let mut guarded = original.clone();
    guarded["rows"][8]["detail"] = serde_json::json!(format!(
        "{}\ninline-only-tag",
        "preserve this item in the trusted evidence store ".repeat(12)
    ));
    let protected_request = serde_json::json!({
        "content":guarded.to_string(),"format":"json","fidelity":"reversible","keep_ratio":0.1,
        "preserve_patterns":["(?m)^inline-only-tag$"]
    });
    let protected = client
        .post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Store-Originals", "true")
        .send(protected_request.to_string().as_bytes())
        .unwrap();
    assert_eq!(protected.status(), 200);
    let protected: serde_json::Value = serde_json::from_str(&body_text(protected)).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(protected["content"].as_str().unwrap()).unwrap(),
        guarded
    );
    let audit: tokenfold_core::report::CompressionReport =
        serde_json::from_value(protected["report"].clone()).unwrap();
    assert!(audit.protected_rows_preserved());
    let blobs: Vec<_> = std::fs::read_dir(store.join("default"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "bin"))
        .collect();
    // Consent still allows the ordinary whole-input backup, but no per-row evidence.
    assert_eq!(blobs.len(), 1);
    assert_eq!(
        std::fs::read(&blobs[0]).unwrap(),
        guarded.to_string().as_bytes()
    );

    let response = client
        .post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Store-Originals", "true")
        .send(body.to_string().as_bytes())
        .unwrap();
    let receipt_id = response.headers()["x-tokenfold-receipt-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let report: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
    assert_eq!(report["report"]["fidelity"], "reversible");
    assert_eq!(report["report"]["retrieval"]["ttl_seconds"], 86_400);
    let raw = wait_for_receipt(&receipts.join(format!("{receipt_id}.receipt.json")));
    let receipt: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let diff = &receipt["diff"];
    let count = |key: &str| diff[key].as_u64().unwrap() as usize;
    let common = count("prefix_bytes") + count("suffix_bytes");
    assert_eq!(common + count("removed_bytes"), original.to_string().len());
    assert_eq!(
        common + count("inserted_bytes"),
        report["content"].as_str().unwrap().len()
    );
    assert!(!raw.contains("preserve this item"));
    let output: serde_json::Value =
        serde_json::from_str(report["content"].as_str().unwrap()).unwrap();
    let (index, hash) = output["rows"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .find_map(|(index, row)| row["$tf_ref"]["hash"].as_str().map(|hash| (index, hash)))
        .unwrap();
    let retrieve = || {
        client
            .get(proxy.url(&format!("/v1/retrieve/{hash}")))
            .call()
            .unwrap()
    };
    let response = retrieve();
    assert_eq!(response.status(), 200);
    let body: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
    assert_eq!(body["content"], original["rows"][index].to_string());
    assert_eq!(
        body["strategies"],
        serde_json::json!([{"id":"json_prune","version":"1.3.0"}])
    );
    let wire = serde_json::json!({"text":report["content"],"store":{"data_dir":root}}).to_string();
    let restore = || -> serde_json::Value {
        serde_json::from_str(&tokenfold_core::sdk::restore_json(&wire).unwrap()).unwrap()
    };
    assert_eq!(
        restore(),
        serde_json::json!({"output":original.to_string()})
    );

    // Expire a real published marker without waiting for the minimum recoverable lifetime.
    let path = store.join("default").join(format!("{hash}.meta.json"));
    let mut metadata: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(metadata["ttl_seconds"], 86_400);
    metadata["stored_at_unix"] = serde_json::json!(0);
    std::fs::write(path, serde_json::to_vec(&metadata).unwrap()).unwrap();

    let expired = retrieve();
    assert_eq!(expired.status(), 410);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body_text(expired)).unwrap(),
        serde_json::json!({"status":"expired","source":"proxy_store"})
    );
    let reply = restore();
    assert_eq!(reply["error"]["code"], "expired");
    assert!(reply.get("output").is_none());
    drop(proxy);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn invalid_model_override_never_forwards_the_unredacted_provider_request() {
    let root = unique_temp_path("invalid_model_override");
    std::fs::create_dir(&root).unwrap();
    let config = root.join("tokenfold.toml");
    let models = root.join("models.toml");
    std::fs::write(&config, "[policy]\nreserve_output_tokens = 0\n").unwrap();
    std::fs::write(&models, "[broken-model-table\n").unwrap();
    for mode in [&[][..], LEGACY_ENVELOPE] {
        verify_invalid_model_override(&config, &root, mode, false);
        verify_invalid_model_override(&config, &root, mode, true);
    }
    verify_invalid_gemini_model_override(&config, &root);
    std::fs::remove_file(config).unwrap();
    std::fs::remove_file(models).unwrap();
    std::fs::remove_dir(root).unwrap();
}

fn verify_invalid_gemini_model_override(config: &Path, root: &Path) {
    let (upstream, received) = spawn_echo_upstream_for(1);
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{upstream}"),
        &[
            "--config",
            config.to_str().unwrap(),
            "--upstream-provider",
            "gemini",
            "--cache-mode",
            "token",
        ],
        &[
            ("TOKENFOLD_CONFIG_DIR", root.to_str().unwrap()),
            ("TOKENFOLD_POLICY_DEADLINE_MS", "1"),
        ],
    );
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .build()
        .into();
    let post = |path: &str, wire: &[u8]| {
        client
            .post(proxy.url(path))
            .header("Content-Type", "application/json")
            .send(wire)
            .unwrap()
    };
    // Gemini identifies the model in the route, not the body.
    let wire = serde_json::json!({
        "padding": vec![0; 40000],
        "contents": [{"role":"user","parts":[{"text":"hello"}]}]
    })
    .to_string();
    assert_eq!(post(P20_GENERATE, wire.as_bytes()).status(), 500);
    assert!(received.lock().unwrap().is_empty());
    assert_eq!(post(P20_GENERATE, br#"{"metadata":true}"#).status(), 422);
    let non_chat = br#"{ "contents": [{"parts":[{"text":"hello"}]}] }"#;
    assert_eq!(
        post("/v1beta/models/gemini-2.5-flash:countTokens", non_chat).status(),
        200
    );
    assert_eq!(*received.lock().unwrap(), non_chat);
}

fn verify_invalid_model_override(config: &Path, root: &Path, mode: &[&str], slow_inspection: bool) {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let address = upstream.server_addr().to_string();
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{address}"),
        &[
            mode,
            &["--config", config.to_str().unwrap(), "--workers", "1"],
        ]
        .concat(),
        &[
            ("TOKENFOLD_CONFIG_DIR", root.to_str().unwrap()),
            (
                "TOKENFOLD_POLICY_DEADLINE_MS",
                if slow_inspection { "1" } else { "25" },
            ),
        ],
    );
    let captured = thread::spawn(move || {
        if let Some(request) = upstream.recv_timeout(Duration::from_secs(2)).unwrap() {
            request.respond(Response::empty(200)).unwrap();
            true
        } else {
            false
        }
    });
    let payload = serde_json::json!({"model":"gpt-4o","messages":[
        {"role":"user","content":"sk-proj-synthetic_never_forward_test_value"}
    ]})
    .to_string();
    // The optional metadata pass may run out of time before reaching the model.
    let wire = if slow_inspection {
        format!(
            r#"{{"padding":[{}],{}"#,
            "0,".repeat(40000) + "0",
            &payload[1..]
        )
    } else {
        payload.clone()
    };
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let response = client
        .post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .send(wire.as_bytes())
        .unwrap();
    let status = response.status();
    let response_body = body_text(response);
    let forwarded = captured.join().unwrap();
    let local = client
        .post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .send(
            serde_json::json!({"content":payload})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    assert_eq!(status, 500);
    assert!(
        !forwarded,
        "a misconfigured reserve must not bypass mandatory redaction"
    );
    assert!(!response_body.contains("models.toml"));
    assert_eq!(local.status(), 500);
    assert!(!body_text(local).contains("models.toml"));
}

#[test]
fn proxy_local_unregistered_provider_count_is_approximate() {
    let proxy = ProxyProcess::start("http://127.0.0.1:1", &["--workers", "1"]);
    let payload =
        br#"{"model":"unregistered-tokenizer","messages":[{"role":"user","content":"hello"}]}"#;
    let response = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .send(
            serde_json::json!({"content": std::str::from_utf8(payload).unwrap()})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    let result: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
    assert_eq!(result["report"]["format"], "openai_json");
    assert_eq!(result["report"]["estimator"]["is_exact"], false);
    assert_eq!(result["content"], std::str::from_utf8(payload).unwrap());
}

#[test]
fn proxy_local_reserved_output_tokens_report_the_provider_input_budget() {
    let config = unique_temp_path("proxy_reserved_output").with_extension("toml");
    std::fs::write(&config, "[policy]\nreserve_output_tokens = 127994\n").unwrap();
    let proxy = ProxyProcess::start_with_env(
        "http://127.0.0.1:1",
        &["--config", config.to_str().unwrap(), "--workers", "1"],
        &[(
            "TOKENFOLD_CONFIG_DIR",
            config.with_extension("missing").to_str().unwrap(),
        )],
    );
    std::fs::remove_file(config).unwrap();
    let payload = serde_json::json!({"model":"gpt-4o","messages":[
        {"role":"system","content":"These system instructions must be preserved exactly."}
    ]})
    .to_string();
    let response = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .send(
            serde_json::json!({"content":payload})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    let result: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
    assert_eq!(result["content"], payload);
    assert_eq!(result["report"]["budget"]["target_tokens"], 6);
    assert_eq!(result["report"]["budget"]["status"], "unreachable");
}

#[test]
fn compressor_controls_restrict_local_and_provider_paths_without_disabling_redaction() {
    for mode in [&[][..], LEGACY_ENVELOPE] {
        let (upstream, received) = spawn_echo_upstream();
        let flags = [
            mode,
            &["--workers", "1", "--compressors", "secret_redaction"],
        ]
        .concat();
        let proxy = ProxyProcess::start(&format!("http://{upstream}"), &flags);
        let plain = r#"{ "items": [1, 2] }"#;
        let local = ureq::post(proxy.url("/v1/compress"))
            .header("Content-Type", "application/json")
            .send(serde_json::json!({"content":plain}).to_string().as_bytes())
            .unwrap()
            .body_mut()
            .read_to_string()
            .unwrap();
        let local: serde_json::Value = serde_json::from_str(&local).unwrap();
        assert_eq!(local["content"], plain);

        let mut request = chat_with_one_tool_result();
        let sample = "sk-TESTONLY0123456789abcdefghijkl";
        request["messages"][0]["content"] = serde_json::json!(sample);
        let raw = request.to_string();
        let response = ureq::post(proxy.url("/v1/chat/completions"))
            .header("Content-Type", "application/json")
            .send(raw.as_bytes())
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(
            received.lock().unwrap().as_slice(),
            raw.replace(sample, "[REDACTED:api_key]").as_bytes(),
        );
    }
}

#[test]
fn proxy_compressor_controls_distinguish_bad_flags_and_config() {
    let run = |args: &[&str]| {
        Command::new(bin())
            .args(["--upstream", "http://127.0.0.1:1", "--insecure-upstream"])
            .args(args)
            .output()
            .unwrap()
    };
    let bad_flag = run(&["--disable", "not_a_compressor"]);
    assert_eq!(bad_flag.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad_flag.stderr).contains("unknown compressor ID"));
    let config = unique_temp_path("invalid_compressor_config").with_extension("toml");
    std::fs::write(
        &config,
        "[compression]\ncompressors = [\"not_a_compressor\"]\n",
    )
    .unwrap();
    let bad_config = run(&["--config", config.to_str().unwrap()]);
    std::fs::remove_file(config).unwrap();
    assert_eq!(bad_config.status.code(), Some(5));
    assert!(String::from_utf8_lossy(&bad_config.stderr).contains("unknown compressor ID"));
}

#[test]
fn malformed_provider_json_only_changes_for_secret_redaction() {
    let key = "sk-proj-synthetic_passthrough_never_a_key";
    let raw = |value: &str| {
        let mut bytes = b"{ \"messages\": [{\"role\":\"tool\",\"content\":\"start ".to_vec();
        bytes.push(0xff);
        bytes.extend_from_slice(value.as_bytes());
        bytes.push(0xfe);
        bytes
    };
    let ledger = unique_temp_path("malformed_json").with_extension("db");
    let (upstream_addr, received) = spawn_echo_upstream();
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{upstream_addr}"),
        &["--observations"],
        &[
            ("TOKENFOLD_ANALYTICS_ENABLED", "true"),
            ("TOKENFOLD_ANALYTICS_LEDGER_DB", ledger.to_str().unwrap()),
        ],
    );
    let response = ureq::post(proxy.url("/v1/messages"))
        .header("Content-Type", "application/json")
        .send(raw(key).as_slice())
        .unwrap();
    assert_eq!(
        response.headers()["x-tokenfold-skip-reason"],
        "invalid_json"
    );
    assert!(received.lock().unwrap().as_slice() == raw("[REDACTED:api_key]"));
    wait_for_events(&proxy, 1);
    assert!(!proxy.stderr_snapshot().contains(key));
    let row = std::fs::read_to_string(&ledger).unwrap();
    assert!(!row.contains(key));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&row).unwrap()["bypass_reason"],
        "invalid_json"
    );
    drop(proxy);
    std::fs::remove_file(&ledger).unwrap();
    std::fs::remove_file(ledger.with_extension("db.lock")).unwrap();
}

#[test]
fn malformed_provider_passthrough_does_not_grow_short_masks() {
    let (upstream_addr, received) = spawn_echo_upstream();
    let proxy = ProxyProcess::start(&format!("http://{upstream_addr}"), &["--observations"]);
    let body = b"{\"text\":\"\xff Bearer x";
    let response = ureq::post(proxy.url("/v1/messages"))
        .header("Content-Type", "application/json")
        .send(body.as_slice())
        .unwrap();
    assert_eq!(
        response.headers()["x-tokenfold-skip-reason"],
        "invalid_json"
    );
    assert_eq!(
        received.lock().unwrap().as_slice(),
        b"{\"text\":\"\xff Bearer *"
    );
}

#[test]
fn valid_ndjson_is_not_treated_as_a_malformed_json_document() {
    let (upstream_addr, received) = spawn_echo_upstream();
    let proxy = ProxyProcess::start(&format!("http://{upstream_addr}"), &[]);
    let body = b"{\"line\":1}\n{\"content\":\"sk-proj-synthetic_ndjson_never_a_key\"}\n";
    let response = ureq::post(proxy.url("/v1/batch-stream"))
        .header("Content-Type", "application/x-ndjson")
        .send(body.as_slice())
        .unwrap();
    assert_eq!(received.lock().unwrap().as_slice(), body);
    assert!(!response.headers().contains_key("x-tokenfold-skip-reason"));
}

#[test]
fn content_encoded_requests_are_forwarded_without_inspection() {
    let (upstream_addr, received) = spawn_echo_upstream();
    let ledger = unique_temp_path("coded_request").with_extension("db");
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{upstream_addr}"),
        &[],
        &[
            ("TOKENFOLD_ANALYTICS_ENABLED", "true"),
            ("TOKENFOLD_ANALYTICS_LEDGER_DB", ledger.to_str().unwrap()),
        ],
    );
    // Deliberately parseable under a test coding: inspecting by media type alone would minify it.
    let raw = br#"{ "model": "gpt-4", "messages": [{ "role": "user", "content": "hello" }] }"#;
    let response = ureq::post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .header("Content-Encoding", "identity, test-coding")
        .send(raw.as_slice())
        .unwrap();

    assert_eq!(received.lock().unwrap().as_slice(), raw);
    assert_eq!(
        response.headers()["x-echo-content-encoding"],
        "identity, test-coding"
    );
    assert_eq!(
        response.headers()["x-tokenfold-skip-reason"],
        "content_encoding"
    );
    assert!(!response.headers().contains_key("x-tokenfold-status"));
    let event = wait_for_events(&proxy, 1).remove(0);
    assert!(event.model.is_none());
    assert!(event.local_before_tokens.is_none());
    assert_eq!(event.feature_digest, Some(host_feature_digest(&proxy)));
    let row: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&ledger).unwrap()).unwrap();
    assert_eq!(row["bypass_reason"], "content_encoding");
    assert!(row["model"].is_null());
    drop(proxy);
    std::fs::remove_file(&ledger).unwrap();
    std::fs::remove_file(ledger.with_extension("db.lock")).unwrap();
}

#[test]
fn observe_mode_projects_savings_without_rewriting_or_retaining_request_bodies() {
    for adapter in [false, true] {
        let (addr, captured) = spawn_echo_upstream_for(5);
        let ledger = unique_temp_path("observe_ledger").with_extension("db");
        let store = unique_temp_path("observe_evidence");
        let mut args = vec![
            "--observe",
            "--workers",
            "1",
            "--retrieval-backend",
            "filesystem",
            "--retrieval-gc-interval-secs",
            "0",
            "--retrieval-store-path",
            store.to_str().unwrap(),
        ];
        if adapter {
            args.extend(["--observations", "--representation", "folded"]);
        } else {
            args.extend(LEGACY_ENVELOPE);
        }
        let fixture = "sk-TESTONLY0123456789abcdefghijkl";
        let body = serde_json::to_vec_pretty(&chat_with_one_tool_result()).unwrap();
        let cap = (body.len() + 64).to_string();
        args.extend(["--max-compress-bytes", &cap]);
        let proxy = ProxyProcess::start_with_env(
            &format!("http://{addr}"),
            &args,
            &[
                ("TOKENFOLD_ANALYTICS_ENABLED", "true"),
                ("TOKENFOLD_ANALYTICS_LEDGER_DB", ledger.to_str().unwrap()),
            ],
        );

        let response = ureq::post(proxy.url("/v1/chat/completions"))
            .header("Content-Type", "application/json")
            .header("X-TokenFold-Store-Originals", "true")
            .header("X-TokenFold-Session-Id", "test-observe-session")
            .send(&body)
            .unwrap();
        assert_eq!(response.status(), 200);
        assert!(!response.headers().contains_key("x-tokenfold-savings-pct"));
        assert!(!response.headers().contains_key("x-tokenfold-status"));
        assert_eq!(
            response.headers()["x-tokenfold-feature-digest"]
                .to_str()
                .unwrap(),
            host_feature_digest(&proxy)
        );
        assert_eq!(captured.lock().unwrap().as_slice(), body);
        let first = serde_json::to_value(&wait_for_events(&proxy, 1)[0]).unwrap();
        assert_eq!(first["status"], "observed");
        let projected = first["projected_saved_tokens"]
            .as_u64()
            .expect("projected tokens");
        assert!(projected > 0);
        assert_eq!(first["local_before_tokens"], first["local_after_tokens"]);

        let oversize = vec![b'x'; cap.parse::<usize>().unwrap() + 1];
        let malformed = format!(r#"{{"content":"{fixture}","#);
        for (body, header, skip) in [
            (
                body.as_slice(),
                Some(("X-TokenFold-Mode", "passthrough")),
                "client_bypass",
            ),
            (
                body.as_slice(),
                Some(("Content-Encoding", "gzip")),
                "content_encoding",
            ),
            (oversize.as_slice(), None, "oversized"),
            (malformed.as_bytes(), None, "invalid_json"),
        ] {
            let mut request = ureq::post(proxy.url("/v1/chat/completions"))
                .header("Content-Type", "application/json");
            if let Some((name, value)) = header {
                request = request.header(name, value);
            }
            let response = request.send(body).unwrap();
            assert_eq!(response.headers()["x-tokenfold-skip-reason"], skip);
            assert_eq!(captured.lock().unwrap().as_slice(), body);
        }
        let events = wait_for_events(&proxy, 5);
        for event in &events[1..] {
            let value = serde_json::to_value(event).unwrap();
            assert_eq!(value["status"], "observed");
            assert!(value.get("projected_saved_tokens").is_none());
        }
        let stats: serde_json::Value =
            serde_json::from_str(&body_text(ureq::get(proxy.url("/stats")).call().unwrap()))
                .unwrap();
        assert_eq!(stats["requests"], 5);
        assert_eq!(stats["saved_tokens"], 0);
        let rows = stats["recent_requests"].as_array().unwrap();
        assert!(
            rows.iter()
                .all(|row| row["status"] == "observed" && row["saved_tokens"] == 0)
        );
        assert_eq!(
            rows.iter()
                .filter_map(|row| row["projected_saved_tokens"].as_u64())
                .collect::<Vec<_>>(),
            [projected]
        );
        assert!(!store.join("default").exists());
        let local = ureq::post(proxy.url("/v1/compress"))
            .header("Content-Type", "application/json")
            .send(
                serde_json::json!({"content": fixture})
                    .to_string()
                    .as_bytes(),
            )
            .unwrap();
        assert!(body_text(local).contains("[REDACTED:api_key]"));
        assert!(!proxy.stderr_snapshot().contains(fixture));
        assert!(!std::fs::read_to_string(&ledger).unwrap().contains(fixture));
        drop(proxy);
        std::fs::remove_file(&ledger).unwrap();
        std::fs::remove_file(ledger.with_extension("db.lock")).unwrap();
        if store.is_dir() {
            std::fs::remove_dir(&store).unwrap();
        }
    }
}

#[test]
fn explicit_token_envelope_mode_minifies_chat_json_before_forwarding_upstream() {
    let (upstream_addr, received) = spawn_echo_upstream();
    // No --target-tokens: an unreachable target short-circuits the pipeline before any
    // transform runs (see pipeline.rs), which isn't what this test is exercising — this test
    // wants explicit envelope mode without a target so it can minify to the safe floor.
    let proxy = ProxyProcess::start(&format!("http://{upstream_addr}"), LEGACY_ENVELOPE);

    let filler = "restate this exact background context every single turn please. ".repeat(100);
    let payload = serde_json::json!({
        "model": "gpt-4.5-preview",
        "messages": [
            {"role": "system", "content": "You are a helpful assistant.\nKeep the \"quoted\" text."},
            {"role": "user", "content": filler},
        ]
    });
    // Pretty-printed on the wire so `json_minify` (always on, no `--experimental` needed) has
    // real structural whitespace to strip — the message content itself is protected floor and
    // untouched by any default transform, so a compact-JSON body would show zero savings here.
    let raw_body = serde_json::to_vec_pretty(&payload).unwrap();
    let raw_len = raw_body.len();

    let response = ureq::post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .header("Content-Encoding", "Identity")
        .header("Authorization", "Bearer sk-super-secret-upstream-key")
        .send(&raw_body)
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.headers().get("x-tokenfold-status").is_some());

    thread::sleep(Duration::from_millis(100));
    let forwarded = received.lock().unwrap().clone();
    assert!(
        forwarded.len() < raw_len,
        "expected upstream to receive a smaller, compressed body: {} vs original {}",
        forwarded.len(),
        raw_len
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&forwarded).unwrap(),
        payload
    );
    assert_eq!(
        wait_for_events(&proxy, 1)[0].model,
        Some(ModelResolution::Known {
            model: "gpt-4.5-preview".into(),
            tokenizer: "o200k_base".into(),
        })
    );

    // The Authorization credential must reach upstream (pass-through auth)...
    // ...but must never be echoed into the proxy's own stderr access log.
    assert!(
        !proxy
            .stderr_snapshot()
            .contains("sk-super-secret-upstream-key")
    );
}

#[test]
fn passthrough_bypass_header_skips_compression() {
    let (upstream_addr, received) = spawn_echo_upstream();
    let proxy = ProxyProcess::start(
        &format!("http://{upstream_addr}"),
        &["--target-tokens", "1"],
    );

    let payload = serde_json::json!({
        "messages": [{"role": "user", "content": "hello ".repeat(50)}]
    });
    let raw = serde_json::to_vec(&payload).unwrap();

    let response = ureq::post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Bypass", "true")
        .send(&raw)
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.headers().get("x-tokenfold-status").is_none());
    let digest = response.headers()["x-tokenfold-feature-digest"]
        .to_str()
        .unwrap();
    assert_ne!(digest, host_feature_digest(&proxy));
    assert_eq!(
        wait_for_events(&proxy, 1)[0].feature_digest.as_deref(),
        Some(digest)
    );

    thread::sleep(Duration::from_millis(100));
    assert_eq!(*received.lock().unwrap(), raw);
}

#[test]
fn passthrough_controls_on_local_compress_skip_transforms_and_storage_not_redaction() {
    let store = unique_temp_path("local_passthrough_store");
    let proxy = ProxyProcess::start(
        "https://example.invalid",
        &["--retrieval-store-path", store.to_str().unwrap()],
    );
    let original = r#"{ "events": [true, false] }"#;
    let run = |header, value, content| {
        let response = ureq::post(proxy.url("/v1/compress"))
            .header("Content-Type", "application/json")
            .header(header, value)
            .header("X-TokenFold-Store-Originals", "true")
            .send(
                serde_json::json!({"content":content,"format":"json"})
                    .to_string()
                    .as_bytes(),
            )
            .unwrap();
        assert_eq!(
            response.headers()["x-tokenfold-skip-reason"],
            "client_bypass"
        );
        serde_json::from_str::<serde_json::Value>(&body_text(response)).unwrap()
    };
    let legacy = run("X-TokenFold-Bypass", "true", original);
    let mode = run("X-TokenFold-Mode", "passthrough", original);
    assert_eq!(legacy["content"], original);
    assert_eq!(legacy["report"]["status"], "passthrough");
    assert_eq!(legacy["report"]["transforms"].as_array().unwrap().len(), 1);
    assert_eq!(
        legacy["report"]["feature_digest"],
        mode["report"]["feature_digest"]
    );
    assert!(mode["report"]["retrieval"].is_null());
    assert!(!store.exists(), "a bypass must not publish the original");

    let normal = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Store-Originals", "true")
        .send(
            serde_json::json!({"content":original,"format":"json"})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    let normal: serde_json::Value = serde_json::from_str(&body_text(normal)).unwrap();
    assert_ne!(
        normal["report"]["feature_digest"],
        mode["report"]["feature_digest"]
    );

    let redacted = run(
        "X-TokenFold-Mode",
        "passthrough",
        r#"{ "content": "sk-proj-synthetic-passthrough-not-a-key" }"#,
    );
    assert_eq!(
        redacted["content"],
        r#"{ "content": "[REDACTED:api_key]" }"#
    );
    assert_eq!(
        redacted["report"]["feature_digest"],
        mode["report"]["feature_digest"]
    );

    let messages = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Mode", "passthrough")
        .send(br#"{"messages":[{"role":"user","content":"keep  this\nexactly"}]}"#.as_slice())
        .unwrap();
    let messages: serde_json::Value = serde_json::from_str(&body_text(messages)).unwrap();
    assert_eq!(messages["messages"][0]["content"], "keep  this\nexactly");
    assert_eq!(messages["report"]["bypass"]["reason"], "client_bypass");
    drop(proxy);
    std::fs::remove_dir_all(store).unwrap();
}

#[test]
fn passthrough_controls_mode_is_stripped_and_invalid_values_are_not_forwarded() {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(
        &format!("http://{}", upstream.server_addr()),
        &["--upstream-timeout-secs", "2"],
    );
    let raw = b"{ \"messages\": [{\"role\":\"user\",\"content\":\"unchanged\"}] }";
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    for (route, mode) in [
        ("/v1/chat/completions", "private-invalid-mode"),
        ("/v1/compress", "private-invalid-mode"),
    ] {
        let body = if route == "/v1/compress" {
            br#"{"content":"local"}"#.as_slice()
        } else {
            raw.as_slice()
        };
        let response = client
            .post(proxy.url(route))
            .header("Content-Type", "application/json")
            .header("X-TokenFold-Mode", mode)
            .send(body)
            .unwrap();
        assert_eq!(response.status(), 400);
        assert!(!body_text(response).contains(mode));
    }
    let duplicate = raw_request(
        &proxy.addr,
        &format!(
            "POST /v1/chat/completions HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nX-TokenFold-Mode: passthrough\r\nx-tokenfold-mode: passthrough\r\nContent-Length: {}\r\n\r\n{}",
            raw.len(),
            std::str::from_utf8(raw).unwrap(),
        ),
    );
    assert!(duplicate.starts_with("HTTP/1.1 400"), "{duplicate}");
    assert!(duplicate.contains("duplicate X-TokenFold-Mode"));
    assert!(
        upstream
            .recv_timeout(Duration::from_millis(30))
            .unwrap()
            .is_none()
    );
    let handled = thread::spawn(move || {
        let mut request = upstream
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert!(
            request
                .headers()
                .iter()
                .all(|header| !header.field.equiv("X-TokenFold-Mode"))
        );
        let mut body = Vec::new();
        request.as_reader().read_to_end(&mut body).unwrap();
        assert_eq!(body, raw);
        request.respond(Response::from_string("ok")).unwrap();
    });
    let response = client
        .post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Mode", "passthrough")
        .send(raw.as_slice())
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()["x-tokenfold-skip-reason"],
        "client_bypass"
    );
    handled.join().unwrap();
}

fn spawn_sse_upstream(chunks: Vec<&'static str>) -> String {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let addr = server.server_addr().to_string();
    thread::spawn(move || {
        if let Ok(request) = server.recv() {
            let body = chunks.concat();
            let headers = vec![Header::from_bytes("Content-Type", "text/event-stream").unwrap()];
            // data_length = None forces tiny_http to stream via chunked transfer-encoding
            // instead of buffering the whole body behind a Content-Length header.
            let _ = request.respond(Response::new(
                StatusCode(200),
                headers,
                std::io::Cursor::new(body.into_bytes()),
                None,
                None,
            ));
        }
    });
    addr
}

#[test]
fn sse_response_passes_through_with_event_stream_content_type() {
    let upstream_addr = spawn_sse_upstream(vec![
        "data: first\n\n",
        "data: second\n\n",
        "data: [DONE]\n\n",
    ]);
    let proxy = ProxyProcess::start(&format!("http://{upstream_addr}"), &[]);

    let mut response = ureq::get(proxy.url("/v1/chat/completions")).call().unwrap();
    assert_eq!(response.status(), 200);
    let content_type = response
        .headers()
        .get("content-type")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(content_type.contains("text/event-stream"));
    // SSE responses are never compressed/rewritten and never get X-TokenFold-* headers attached
    // to the response (they reflect the request side only, and this GET has no request body).
    let mut text = String::new();
    response
        .body_mut()
        .as_reader()
        .read_to_string(&mut text)
        .unwrap();
    assert!(text.contains("data: first"));
    assert!(text.contains("data: [DONE]"));
}

#[test]
fn small_chunked_anthropic_sse_arrives_before_the_upstream_finishes() {
    const FIRST: &[u8] = b"event: ping\ndata: {\"type\":\"ping\"}\n\n";
    const LAST: &[u8] = b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
    let origin = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(
        &format!("http://{}", origin.server_addr()),
        &["--stateless", "--workers", "1"],
    );
    let (release, hold) = std::sync::mpsc::channel();
    let upstream = thread::spawn(move || {
        let mut request = origin
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(request.url(), "/v1/messages");
        std::io::copy(request.as_reader(), &mut std::io::sink()).unwrap();
        let mut stream = request.into_writer();
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n").unwrap();
        for chunk in [FIRST, LAST] {
            write!(stream, "{:x}\r\n", chunk.len()).unwrap();
            stream.write_all(chunk).unwrap();
            stream.write_all(b"\r\n").unwrap();
            stream.flush().unwrap();
            if chunk == FIRST && hold.recv_timeout(Duration::from_secs(6)).is_err() {
                return;
            }
        }
        stream.write_all(b"0\r\n\r\n").unwrap();
        stream.flush().unwrap();
    });
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(3)))
        .build()
        .into();
    let mut response = client.post(proxy.url("/v1/messages"))
        .header("Content-Type", "application/json")
        .send(br#"{"model":"claude-sonnet-4-6","max_tokens":32,"stream":true,"messages":[{"role":"user","content":"loopback"}]}"#)
        .expect("response headers must arrive while the upstream holds the terminal event");
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    assert_eq!(
        response
            .headers()
            .get_all("transfer-encoding")
            .iter()
            .count(),
        1
    );
    assert!(!response.headers().contains_key("content-length"));
    let mut body = response.body_mut().as_reader();
    let mut first = vec![0; FIRST.len()];
    body.read_exact(&mut first)
        .expect("the small initial event must not wait for the terminal event");
    assert_eq!(first, FIRST);
    release.send(()).unwrap();
    let mut tail = Vec::new();
    body.read_to_end(&mut tail).unwrap();
    assert_eq!(tail, LAST);
    upstream.join().unwrap();
}

#[test]
fn held_open_sse_does_not_block_health_checks() {
    struct SlowBody(bool);
    impl Read for SlowBody {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if !self.0 {
                self.0 = true;
                let chunk = b"data: first\n\n";
                buf[..chunk.len()].copy_from_slice(chunk);
                return Ok(chunk.len());
            }
            thread::sleep(Duration::from_secs(2));
            Ok(0)
        }
    }

    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let upstream_addr = upstream.server_addr().to_string();
    thread::spawn(move || {
        if let Ok(request) = upstream.recv() {
            let headers = vec![Header::from_bytes("Content-Type", "text/event-stream").unwrap()];
            let _ = request.respond(Response::new(
                StatusCode(200),
                headers,
                SlowBody(false),
                None,
                None,
            ));
        }
    });
    let proxy = ProxyProcess::start(&format!("http://{upstream_addr}"), &["--workers", "1"]);
    let stream_url = proxy.url("/v1/chat/completions");
    let stream = thread::spawn(move || {
        let mut response = ureq::get(stream_url).call().unwrap();
        let mut body = String::new();
        response
            .body_mut()
            .as_reader()
            .read_to_string(&mut body)
            .unwrap();
        body
    });

    thread::sleep(Duration::from_millis(200));
    let start = std::time::Instant::now();
    assert_eq!(ureq::get(proxy.url("/livez")).call().unwrap().status(), 200);
    assert!(start.elapsed() < Duration::from_secs(1));
    assert!(stream.join().unwrap().contains("data: first"));
}

// ---- CL.TE / TE.CL smuggling defense ----

#[test]
fn conflicting_content_length_and_transfer_encoding_is_rejected() {
    let proxy = ProxyProcess::start("https://example.invalid", &[]);
    let raw = "POST /v1/chat/completions HTTP/1.1\r\n\
               Host: localhost\r\n\
               Content-Type: application/json\r\n\
               Content-Length: 4\r\n\
               Transfer-Encoding: chunked\r\n\
               Connection: close\r\n\
               \r\n\
               2\r\n{}\r\n0\r\n\r\n";
    let response = raw_request(&proxy.addr, raw);
    assert!(
        response.starts_with("HTTP/1.1 400"),
        "response was: {response}"
    );
}

#[test]
fn duplicate_conflicting_content_length_headers_are_rejected() {
    let proxy = ProxyProcess::start("https://example.invalid", &[]);
    let raw = "POST /v1/compress HTTP/1.1\r\n\
               Host: localhost\r\n\
               Content-Type: application/json\r\n\
               Content-Length: 2\r\n\
               Content-Length: 999\r\n\
               Connection: close\r\n\
               \r\n\
               {}";
    let response = raw_request(&proxy.addr, raw);
    assert!(
        response.starts_with("HTTP/1.1 400"),
        "response was: {response}; proxy stderr: {}",
        proxy.stderr_snapshot()
    );
}

#[test]
fn a_refused_request_with_a_body_returns_the_refusal_instead_of_resetting() {
    // Regression: the proxy used to reject conflicting framing without reading the request body.
    // Closing a socket that still holds unread inbound bytes makes the peer reset the connection,
    // which discards the 400 the proxy had already written — the client saw a transport fault
    // instead of a refusal, intermittently, and could not tell them apart.
    let proxy = ProxyProcess::start("https://example.invalid", &[]);
    let raw = "POST /v1/chat/completions HTTP/1.1\r\n\
               Host: localhost\r\n\
               Content-Type: application/json\r\n\
               Content-Length: 4\r\n\
               Transfer-Encoding: chunked\r\n\
               Connection: close\r\n\
               \r\n\
               2\r\n{}\r\n0\r\n\r\n";

    for attempt in 1..=10 {
        let mut stream = TcpStream::connect(&proxy.addr).unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let body = complete_refusal(stream, 400, &format!("framing refusal {attempt}/10"));
        // The parser can reject before the application sees headers.
        if !body.is_empty() {
            assert_eq!(
                body,
                serde_json::to_vec(&serde_json::json!({"error":"conflicting Content-Length and Transfer-Encoding headers"})).unwrap()
            );
        }
    }
}

// ---- request body size limit ----

#[test]
fn compression_size_cap_forwards_admitted_chunked_bytes_without_inspection() {
    let at_cap = br#"{ "model": "gpt-4o-mini", "messages": [ { "role": "user", "content": "keep this" } ] }"#;
    let mut over = at_cap.to_vec();
    over.push(b' ');
    let mut over_admission = over.clone();
    over_admission.push(b' ');
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let ledger = unique_temp_path("compression_size_cap").with_extension("db");
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{}", upstream.server_addr()),
        &[
            "--cache-mode",
            "token",
            "--envelope-minify",
            "--max-compress-bytes",
            &at_cap.len().to_string(),
            "--max-body-bytes",
            &over.len().to_string(),
            "--workers",
            "1",
            "--retrieval-backend",
            "memory",
        ],
        &[
            ("TOKENFOLD_ANALYTICS_ENABLED", "true"),
            ("TOKENFOLD_ANALYTICS_LEDGER_DB", ledger.to_str().unwrap()),
        ],
    );
    let server = thread::spawn(move || {
        let mut forwarded = Vec::new();
        for _ in 0..2 {
            let mut request = upstream
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            let mut bytes = Vec::new();
            request.as_reader().read_to_end(&mut bytes).unwrap();
            assert!(
                request
                    .headers()
                    .iter()
                    .all(|h| !h.field.equiv("X-TokenFold-Store-Originals"))
            );
            forwarded.push(bytes);
            request.respond(Response::from_string("{}")).unwrap();
        }
        forwarded
    });
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    let post = || {
        client
            .post(proxy.url("/v1/chat/completions"))
            .header("Content-Type", "application/json")
            .header("X-TokenFold-Store-Originals", "true")
    };
    let normal = post().send(at_cap.as_slice()).unwrap();
    assert_eq!(normal.status(), 200);
    assert_eq!(normal.headers()["x-tokenfold-status"], "compressed");
    let digest = normal.headers()["x-tokenfold-feature-digest"].clone();
    drop(normal);
    let skipped = post()
        .send(ureq::SendBody::from_reader(&mut over.as_slice()))
        .unwrap();
    assert_eq!(skipped.status(), 200);
    assert_eq!(skipped.headers()["x-tokenfold-skip-reason"], "oversized");
    assert_eq!(skipped.headers()["x-tokenfold-feature-digest"], digest);
    assert!(!skipped.headers().contains_key("x-tokenfold-status"));
    assert_eq!(body_text(skipped), "{}");
    let refused = post().send(over_admission.as_slice()).unwrap();
    assert_eq!(refused.status(), 413);
    assert_eq!(refused.headers()["x-tokenfold-skip-reason"], "oversized");
    let forwarded = server.join().unwrap();
    assert!(forwarded[0].len() < at_cap.len());
    assert_eq!(forwarded[1], over);

    let events = wait_for_events(&proxy, 2);
    assert!(events[0].model.is_some() && events[0].local_after_tokens.is_some());
    assert_eq!(events[1].model, None);
    assert_eq!(events[1].local_after_tokens, None);
    assert_eq!(events[1].feature_digest.as_deref(), digest.to_str().ok());
    let records = std::fs::read_to_string(&ledger).unwrap();
    assert_eq!(records.lines().count(), 2);
    let last: serde_json::Value = serde_json::from_str(records.lines().last().unwrap()).unwrap();
    assert_eq!(last["bypass_reason"], "oversized");
    let hash = tokenfold_core::retrieval_store::hex_sha256(&over);
    assert_eq!(
        client
            .get(proxy.url(&format!("/v1/retrieve/{hash}")))
            .call()
            .unwrap()
            .status(),
        404
    );
    drop(proxy);
    std::fs::remove_file(&ledger).unwrap();
    std::fs::remove_file(ledger.with_extension("db.lock")).unwrap();
}

#[test]
fn compression_size_cap_zero_preserves_bytes_that_default_redacts() {
    let (addr, captured) = spawn_echo_upstream_for(2);
    let upstream = format!("http://{addr}");
    let key = "sk-proj-synthetic_passthrough_never_a_key";
    let input = serde_json::json!({
        "model": "claude-sonnet-4-6",
        "messages": [{"role": "user", "content": key}],
    })
    .to_string();

    let send = |proxy: &ProxyProcess| {
        ureq::post(proxy.url("/v1/messages"))
            .header("Content-Type", "application/json")
            .send(input.as_bytes())
            .unwrap()
    };
    let default = ProxyProcess::start(&upstream, &[]);
    assert_eq!(send(&default).status(), 200);
    assert_eq!(
        captured.lock().unwrap().as_slice(),
        input.replace(key, "[REDACTED:api_key]").as_bytes()
    );

    let zero = ProxyProcess::start(&upstream, &["--max-compress-bytes", "0"]);
    let response = send(&zero);
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["x-tokenfold-skip-reason"], "oversized");
    assert_eq!(captured.lock().unwrap().as_slice(), input.as_bytes());
}

#[test]
fn compression_size_cap_does_not_change_local_compress() {
    let proxy = ProxyProcess::start("https://example.invalid", &["--max-compress-bytes", "1"]);
    let response = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .send(br#"{"format":"json","content":"{ \"items\" : [ 1, 2 ] }"}"#.as_slice())
        .unwrap();
    assert!(!response.headers().contains_key("x-tokenfold-skip-reason"));
    let value: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
    assert_eq!(value["content"], r#"{"items":[1,2]}"#);
}

#[test]
fn oversized_request_bodies_are_rejected_with_a_reason_before_forwarding() {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(
        &format!("http://{}", upstream.server_addr()),
        &["--max-body-bytes", "10"],
    );
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(3)))
        .build()
        .into();
    for (path, chunked) in [
        ("/v1/compress", false),
        ("/v1/retrieve", false),
        ("/v1/messages", false),
        ("/v1/messages", true),
    ] {
        let request = client
            .post(proxy.url(path))
            .header("Content-Type", "application/octet-stream");
        let response = if chunked {
            request.send(ureq::SendBody::from_reader(&mut b"elevenbytes".as_slice()))
        } else {
            request.send(b"elevenbytes")
        }
        .unwrap();
        assert_eq!(response.status(), 413);
        assert_eq!(response.headers()["x-tokenfold-skip-reason"], "oversized");
        assert_eq!(
            body_text(response),
            r#"{"error":"request body exceeds max_body_bytes"}"#
        );
    }
    assert!(upstream.try_recv().unwrap().is_none());
}

#[test]
fn a_full_worker_queue_refuses_a_normal_expect_request_before_continue() {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(
        &format!("http://{}", upstream.server_addr()),
        &["--stateless", "--workers", "1", "--queue-capacity", "1"],
    );
    let (active, proxy_active) = std::sync::mpsc::channel();
    let (release, finish_uploads) = std::sync::mpsc::channel();
    let provider = thread::spawn(move || {
        let first = upstream
            .recv_timeout(Duration::from_secs(3))
            .unwrap()
            .unwrap();
        active.send(()).unwrap();
        finish_uploads.recv_timeout(Duration::from_secs(5)).unwrap();
        first.respond(Response::from_string("first")).unwrap();
        let mut second = upstream
            .recv_timeout(Duration::from_secs(3))
            .unwrap()
            .unwrap();
        assert!(!second.headers().iter().any(|h| h.field.equiv("expect")));
        let mut body = String::new();
        second.as_reader().read_to_string(&mut body).unwrap();
        assert_eq!(body, "hello");
        second.respond(Response::from_string("second")).unwrap();
    });
    let url = proxy.url("/fixture");
    let first = thread::spawn(move || body_text(ureq::get(url).call().unwrap()));
    proxy_active.recv_timeout(Duration::from_secs(3)).unwrap();

    let connect = || {
        let client = TcpStream::connect(&proxy.addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        BufReader::new(client)
    };
    let upload = b"POST /fixture HTTP/1.1\r\nHost: localhost\r\nContent-Type: text/plain\r\nContent-Length: 5\r\nExpect: 100-continue\r\nConnection: close\r\n\r\n";
    let mut queued = connect();
    queued.get_mut().write_all(upload).unwrap();
    let mut intake = String::new();
    queued.read_line(&mut intake).unwrap();
    assert!(intake.starts_with("HTTP/1.1 100 "), "{intake}");
    intake.clear();
    queued.read_line(&mut intake).unwrap();
    assert_eq!(intake, "\r\n");
    queued.get_mut().write_all(b"hello").unwrap();

    // Keep all probes connected so we measure the saturated proxy, not the listen backlog.
    #[cfg(target_os = "linux")]
    let thread_count = || {
        std::fs::read_dir(format!("/proc/{}/task", proxy.child.id()))
            .unwrap()
            .count()
    };
    #[cfg(target_os = "linux")]
    let baseline = thread_count();
    let mut probes: Vec<_> = (0..9).map(|_| connect()).collect();
    for (i, client) in probes.iter_mut().enumerate() {
        let path = ["/health", "/livez", "/readyz"][i % 3];
        write!(
            client.get_mut(),
            "GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n"
        )
        .unwrap();
    }
    for client in &mut probes {
        let (status, _, _) = framed_response(client, "saturated health probe", 4096);
        assert!(status.starts_with("HTTP/1.1 200 "), "{status}");
    }
    #[cfg(target_os = "linux")]
    assert!(
        thread_count() <= baseline + 1,
        "thread growth under saturation"
    );

    for client in &mut probes {
        client.get_mut().write_all(upload).unwrap();
    }
    for client in &mut probes {
        let (status, headers, body) = small_framed_response(client, "refused Expect request");
        assert!(status.starts_with("HTTP/1.1 503 "), "{status}");
        let headers = headers.to_ascii_lowercase();
        assert!(headers.contains("retry-after: 1\r\n"), "{headers}");
        assert!(headers.contains("connection: close\r\n"), "{headers}");
        assert_eq!(body, br#"{"error":"proxy queue is full"}"#);
    }

    release.send(()).unwrap();
    assert_eq!(first.join().unwrap(), "first");
    let (status, _, body) = small_framed_response(&mut queued, "admitted queued request");
    assert!(status.starts_with("HTTP/1.1 200 "), "{status}");
    assert_eq!(body, b"second");
    provider.join().unwrap();

    let metrics = body_text(ureq::get(proxy.url("/metrics")).call().unwrap());
    assert!(
        metrics
            .lines()
            .any(|line| line == "tokenfold_proxy_queue_depth 0")
    );
    assert!(
        metrics
            .lines()
            .any(|line| line == "tokenfold_proxy_queue_rejected_total 9")
    );
}

#[test]
fn declared_body_limit_is_checked_before_continue() {
    let proxy = ProxyProcess::start("http://127.0.0.1:1", &["--max-body-bytes", "10"]);
    let client = TcpStream::connect(&proxy.addr).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut client = BufReader::new(client);
    client
        .get_mut()
        .write_all(
            b"POST /v1/compress HTTP/1.1\r\nHost: localhost\r\nContent-Length: 11\r\nExpect: 100-continue\r\nConnection: close\r\n\r\n",
        )
        .unwrap();

    let mut status = String::new();
    client.read_line(&mut status).unwrap();
    if status.contains(" 100 ") {
        // Complete the ordinary upload before reporting the unexpected handshake.
        client.get_mut().write_all(b"elevenbytes").unwrap();
    }
    assert!(
        status.contains(" 413 "),
        "unexpected first response: {status:?}"
    );
}

#[test]
fn request_at_the_body_limit_is_forwarded_unchanged() {
    let (upstream_addr, received) = spawn_echo_upstream();
    let proxy = ProxyProcess::start(
        &format!("http://{upstream_addr}"),
        &["--max-body-bytes", "10"],
    );
    let response = ureq::post(proxy.url("/v1/messages"))
        .header("Content-Type", "application/octet-stream")
        .send(b"0123456789")
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(received.lock().unwrap().as_slice(), b"0123456789");
    assert!(!response.headers().contains_key("x-tokenfold-skip-reason"));
}

#[test]
fn body_limit_applies_to_read_only_control_routes() {
    let proxy = ProxyProcess::start("https://example.invalid", &["--max-body-bytes", "10"]);
    for path in ["/health", "/stats"] {
        let response = raw_request(
            &proxy.addr,
            &format!(
                "GET {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 11\r\nConnection: close\r\n\r\nelevenbytes"
            ),
        );
        assert!(response.starts_with("HTTP/1.1 413"), "{response}");
        assert!(
            response
                .to_ascii_lowercase()
                .contains("x-tokenfold-skip-reason: oversized\r\n")
        );
    }
}

// ---- /v1/retrieve, /v1/retrieve/{hash}, /v1/retrieve/stats ----

#[test]
fn store_originals_header_then_retrieve_round_trips_via_v1_retrieve() {
    let store_dir = unique_temp_path("retrieve_roundtrip");
    let store_dir_str = store_dir.to_string_lossy().to_string();
    let proxy = ProxyProcess::start(
        "https://example.invalid",
        &["--retrieval-store-path", &store_dir_str],
    );

    let payload = "the quick brown fox jumps over the lazy dog, over and over.";
    let body = serde_json::json!({"content": payload});
    let compress_response = ureq::post(proxy.url("/v1/compress"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Store-Originals", "true")
        .send(&serde_json::to_vec(&body).unwrap())
        .unwrap();
    assert_eq!(compress_response.status(), 200);

    let hash = tokenfold_core::retrieval_store::hex_sha256(payload.as_bytes());

    // GET /v1/retrieve/{hash}.
    let mut get_response = ureq::get(proxy.url(&format!("/v1/retrieve/{hash}")))
        .call()
        .unwrap();
    assert_eq!(get_response.status(), 200);
    let mut get_text = String::new();
    get_response
        .body_mut()
        .as_reader()
        .read_to_string(&mut get_text)
        .unwrap();
    let get_value: serde_json::Value = serde_json::from_str(&get_text).unwrap();
    assert_eq!(get_value["status"], "found");
    assert_eq!(get_value["source"], "proxy_store");
    assert_eq!(get_value["content"], payload);

    // POST /v1/retrieve { "hash": ... } resolves the same entry.
    let post_body = serde_json::json!({"hash": &hash});
    let mut post_response = ureq::post(proxy.url("/v1/retrieve"))
        .header("Content-Type", "application/json")
        .send(&serde_json::to_vec(&post_body).unwrap())
        .unwrap();
    assert_eq!(post_response.status(), 200);
    let mut post_text = String::new();
    post_response
        .body_mut()
        .as_reader()
        .read_to_string(&mut post_text)
        .unwrap();
    let post_value: serde_json::Value = serde_json::from_str(&post_text).unwrap();
    assert_eq!(post_value["status"], "found");
    assert_eq!(post_value["content"], payload);

    let json_marker = serde_json::json!({
        "$tf_ref": {"hash": hash, "alg": "sha256", "namespace": "default"}
    });
    let marker_body = serde_json::json!({"marker": json_marker.to_string()});
    let mut marker_response = ureq::post(proxy.url("/v1/retrieve"))
        .header("Content-Type", "application/json")
        .send(&serde_json::to_vec(&marker_body).unwrap())
        .unwrap();
    let mut marker_text = String::new();
    marker_response
        .body_mut()
        .as_reader()
        .read_to_string(&mut marker_text)
        .unwrap();
    let marker_value: serde_json::Value = serde_json::from_str(&marker_text).unwrap();
    assert_eq!(marker_value["content"], payload);

    std::fs::remove_dir_all(&store_dir).ok();
}

#[test]
fn retrieve_missing_hash_returns_a_clear_structured_404() {
    let store_dir = unique_temp_path("retrieve_missing");
    let store_dir_str = store_dir.to_string_lossy().to_string();
    let proxy = ProxyProcess::start(
        "https://example.invalid",
        &["--retrieval-store-path", &store_dir_str],
    );

    let missing_hash = "0".repeat(64);
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let response = client
        .get(proxy.url(&format!("/v1/retrieve/{missing_hash}")))
        .call()
        .unwrap();
    assert_eq!(response.status(), 404);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body_text(response)).unwrap(),
        serde_json::json!({"status":"missing","source":"proxy_store"})
    );

    std::fs::remove_dir_all(&store_dir).ok();
}

#[test]
fn retrieve_refuses_a_namespace_outside_the_authorized_set_with_403() {
    // The proxy's retrieval route honors the same authorization boundary as MCP. 403 (not 404)
    // so a caller can tell "I may not look here" from "it is not there".
    let store_dir = unique_temp_path("retrieve_unauthorized");
    let store_dir_str = store_dir.to_string_lossy().to_string();
    let store = tokenfold_core::retrieval_store::RetrievalStore::filesystem(&store_dir);
    let stored = store
        .store(b"private to another tenant", "other", None)
        .unwrap();

    let proxy = ProxyProcess::start_with_env(
        "https://example.invalid",
        &["--retrieval-store-path", &store_dir_str],
        &[("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "mine")],
    );

    // This policy test uses a framed HTTP client. The separate half-close test exercises socket
    // teardown without conflating a partial TCP response with a different authorization result.
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    for hash in [stored.hash, "0".repeat(64)] {
        let mut response = client
            .get(proxy.url(&format!("/v1/retrieve/{hash}")))
            .header("X-TokenFold-Retrieve-Store", "other")
            .call()
            .unwrap();
        assert_eq!(response.status(), 403);
        let body: serde_json::Value =
            serde_json::from_str(&response.body_mut().read_to_string().unwrap()).unwrap();
        // Existing and absent digests must be indistinguishable, and disclose no original bytes.
        assert_eq!(
            body,
            serde_json::json!({"status":"unauthorized","source":"proxy_store"})
        );
    }

    std::fs::remove_dir_all(&store_dir).ok();
}

#[test]
fn retrieval_query_preserves_exact_bytes_and_security_statuses() {
    use tokenfold_core::retrieval_store::RetrievalStore;

    let root = unique_temp_path("retrieve_query");
    let store = RetrievalStore::filesystem(&root);
    let original = "  Résumé parser failed.\r\nKeep the entire original.\r\n";
    let entry = store.store(original.as_bytes(), "mine", None).unwrap();
    let expired = store.store(b"expired parser", "mine", Some(0)).unwrap();
    let oversized = store.store(&[b'x'; 129], "mine", None).unwrap();
    let proxy = ProxyProcess::start_with_env(
        "https://example.invalid",
        &["--retrieval-store-path", root.to_str().unwrap()],
        &[
            ("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "mine"),
            ("TOKENFOLD_RETRIEVAL_MAX_RESTORE_BYTES", "128"),
        ],
    );
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let get = |hash, query, namespace| {
        client
            .get(proxy.url(&format!("/v1/retrieve/{hash}?{query}")))
            .header("X-TokenFold-Retrieve-Store", namespace)
            .call()
            .unwrap()
    };
    let found = get(&entry.hash, "qu%65ry=R%C3%89SUM%C3%89+irrelevant", "mine");
    assert_eq!(found.status(), 200);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body_text(found)).unwrap()["content"],
        original
    );
    for (hash, query, namespace, status) in [
        (&entry.hash, "query=querycanary", "mine", 404),
        (&entry.hash, "query=parser", "other", 403),
        (&expired.hash, "query=unmatched", "mine", 410),
        (&oversized.hash, "query=unmatched", "mine", 413),
        (&entry.hash, "query=parser&qu%65ry=nomatch", "mine", 400),
        (&entry.hash, "query=%FF", "mine", 400),
        (&entry.hash, "query=---", "mine", 400),
    ] {
        let response = get(hash, query, namespace);
        assert_eq!(response.status(), status);
        let body = body_text(response);
        assert!(!body.contains("querycanary"));
        assert!(
            serde_json::from_str::<serde_json::Value>(&body)
                .unwrap()
                .get("content")
                .is_none()
        );
    }
    let post = client
        .post(proxy.url("/v1/retrieve"))
        .header("X-TokenFold-Retrieve-Store", "mine")
        .header("Content-Type", "application/json")
        .send(
            serde_json::json!({"hash":entry.hash,"query":"parser"})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    assert_eq!(post.status(), 200);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body_text(post)).unwrap()["content"],
        original
    );
    drop(proxy);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
#[cfg_attr(
    windows,
    ignore = "manual transport gate: Windows loopback loses half-close responses"
)]
fn retrieval_refusal_delivers_the_full_body_after_client_half_close() {
    let store_dir = unique_temp_path("retrieve_half_close");
    let proxy = ProxyProcess::start_with_env(
        "https://example.invalid",
        &["--retrieval-store-path", store_dir.to_str().unwrap()],
        &[("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "mine")],
    );
    let mut client = TcpStream::connect(&proxy.addr).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    write!(
        client,
        "GET /v1/retrieve/{} HTTP/1.1\r\nHost: localhost\r\nX-TokenFold-Retrieve-Store: other\r\nConnection: close\r\n\r\n",
        "a".repeat(64)
    )
    .unwrap();
    client.shutdown(std::net::Shutdown::Write).unwrap();
    let body = complete_refusal(client, 403, "half-close denial");
    assert_eq!(
        body,
        serde_json::to_vec(&serde_json::json!({"status":"unauthorized","source":"proxy_store"}))
            .unwrap()
    );
}

#[test]
fn retrieve_refuses_an_oversized_restore_with_413_and_no_partial_content() {
    // A restore over the configured budget is refused outright; the entry is never truncated,
    // because a partial JSON row presented as the original would corrupt the recovered context.
    let store_dir = unique_temp_path("retrieve_over_budget");
    let store_dir_str = store_dir.to_string_lossy().to_string();
    let payload = b"{\"row\":1,\"payload\":\"aaaaaaaaaaaaaaaaaaaaaaaa\"}";
    let store = tokenfold_core::retrieval_store::RetrievalStore::filesystem(&store_dir);
    let stored = store.store(payload, "default", None).unwrap();

    let proxy = ProxyProcess::start_with_env(
        "https://example.invalid",
        &["--retrieval-store-path", &store_dir_str],
        &[("TOKENFOLD_RETRIEVAL_MAX_RESTORE_BYTES", "8")],
    );

    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let response = client
        .get(proxy.url(&format!("/v1/retrieve/{}", stored.hash)))
        .call()
        .unwrap();
    assert_eq!(response.status(), 413);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body_text(response)).unwrap(),
        serde_json::json!({
            "status":"over_budget","source":"proxy_store","bytes":payload.len(),"limit_bytes":8
        })
    );

    std::fs::remove_dir_all(&store_dir).ok();
}

#[test]
#[ignore = "manual transport gate for body-free retrieval with raw Connection: close"]
fn retrieval_errors_deliver_full_bodies_on_raw_connection_close() {
    let store_dir = unique_temp_path("retrieve_close");
    let store = tokenfold_core::retrieval_store::RetrievalStore::filesystem(&store_dir);
    let payload = b"opaque restored content";
    let stored = store.store(payload, "default", None).unwrap();
    let proxy = ProxyProcess::start_with_env(
        "https://example.invalid",
        &["--retrieval-store-path", store_dir.to_str().unwrap()],
        &[("TOKENFOLD_RETRIEVAL_MAX_RESTORE_BYTES", "8")],
    );
    for (hash, code, expected) in [
        (
            "0".repeat(64),
            404,
            serde_json::json!({"status":"missing","source":"proxy_store"}),
        ),
        (
            stored.hash,
            413,
            serde_json::json!({
                "status":"over_budget","source":"proxy_store","bytes":payload.len(),"limit_bytes":8
            }),
        ),
    ] {
        let mut client = TcpStream::connect(&proxy.addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        write!(
            client,
            "GET /v1/retrieve/{hash} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let body = complete_refusal(client, code, &format!("retrieval {code}"));
        assert_eq!(body, serde_json::to_vec(&expected).unwrap());
    }
    std::fs::remove_dir_all(&store_dir).ok();
}

#[test]
fn retrieve_post_route_rejects_a_body_with_no_reference() {
    let proxy = ProxyProcess::start("https://example.invalid", &[]);
    let result = ureq::post(proxy.url("/v1/retrieve"))
        .header("Content-Type", "application/json")
        .send(b"{}");
    let err = result.unwrap_err();
    match err {
        ureq::Error::StatusCode(400) => {}
        other => panic!("expected 400, got {other:?}"),
    }
}

// ---- /stats, /v1/retrieve/stats ----

#[test]
fn response_cache_is_opt_in_exact_and_never_bills_a_hit_twice() {
    const JSON: &str = "application/json";
    const SSE: &str = "text/event-stream";
    const REPLY: &str = r#"{"choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12}}"#;
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    for enabled in [false, true] {
        let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let mut args = vec!["--workers", "1", "--no-env-proxy"];
        if enabled {
            args.push("--response-cache");
        }
        let proxy = ProxyProcess::start(&format!("http://{}", upstream.server_addr()), &args);
        let provider = thread::spawn(move || {
            let mut replies = vec![(200, JSON, false); if enabled { 3 } else { 2 }];
            if enabled {
                for case in [
                    (200, JSON, true),
                    (500, JSON, false),
                    (200, JSON, false),
                    (200, SSE, false),
                ] {
                    replies.extend([case; 2]);
                }
            }
            for (status, mime, no_store) in replies {
                let request = upstream
                    .recv_timeout(Duration::from_secs(6))
                    .unwrap()
                    .unwrap();
                assert_eq!(request.url(), "/v1/chat/completions");
                let mut response = Response::from_string(if mime == SSE {
                    "data: [DONE]\n\n"
                } else {
                    REPLY
                })
                .with_status_code(StatusCode(status))
                .with_header(Header::from_bytes("Content-Type", mime).unwrap());
                if no_store {
                    response.add_header(Header::from_bytes("Cache-Control", "no-store").unwrap());
                }
                request.respond(response).unwrap();
            }
            upstream
        });
        let post = |credential: &str, body: &[u8], status: u16, hit: bool, expected: &str| {
            let reply = client
                .post(proxy.url("/v1/chat/completions"))
                .header("Content-Type", JSON)
                .header("Authorization", credential)
                .send(body)
                .unwrap();
            assert_eq!(reply.status(), status);
            assert_eq!(
                reply
                    .headers()
                    .get("x-tokenfold-response-cache")
                    .is_some_and(|v| v == "hit"),
                hit
            );
            assert_eq!(body_text(reply), expected);
        };
        let a = "Bearer private-cache-a";
        let b = "Bearer private-cache-b";
        let body = chat_request("gpt-4o", false);
        post(a, &body, 200, false, REPLY);
        post(a, &body, 200, enabled, REPLY);
        if enabled {
            post(b, &body, 200, false, REPLY);
            post(b, &body, 200, true, REPLY);
            let mut other = body.clone();
            other.push(b' '); // Same JSON value, distinct wire bytes.
            post(a, &other, 200, false, REPLY);
            post(a, &body, 200, true, REPLY);
            for (model, stream, status, expected) in [
                ("gpt-4.1", false, 200, REPLY), // Cache-Control: no-store
                ("gpt-4o-2024-08-06", false, 500, REPLY),
                ("gpt-4o", true, 200, REPLY), // Stream requested, JSON returned.
                ("gpt-4.1-mini", false, 200, "data: [DONE]\n\n"),
            ] {
                let request = chat_request(model, stream);
                for _ in 0..2 {
                    post(a, &request, status, false, expected);
                }
            }
        }
        let upstream = provider.join().unwrap();
        assert!(upstream.try_recv().unwrap().is_none());
        let attempts = if enabled { 11 } else { 2 };
        assert_eq!(wait_for_events(&proxy, attempts).len(), attempts);
        assert!(!proxy.stderr_snapshot().contains("private-cache-"));
    }
}

#[test]
fn pricing_override_controls_budget_admission_settlement_and_route_validation() {
    let dir = unique_temp_path("pricing_override");
    std::fs::create_dir(&dir).unwrap();
    let table = dir.join("models.toml");
    std::fs::write(
        &table,
        "[pricing.\"gpt-4o\"]\ninput=500\ncached=250\noutput=1000\n",
    )
    .unwrap();

    // The request fits 40 microdollars only at the override. Each reply costs exactly 20.
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", upstream.server_addr());
    let proxy = ProxyProcess::start_with_env(
        &origin,
        &[
            "--workers",
            "1",
            "--no-env-proxy",
            "--budget-usd",
            "0.000040",
        ],
        &[("TOKENFOLD_CONFIG_DIR", dir.to_str().unwrap())],
    );
    let provider = thread::spawn(move || {
        for _ in 0..2 {
            let request = upstream
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            request.respond(Response::from_string(
                r#"{"usage":{"prompt_tokens":20,"completion_tokens":10,"total_tokens":30}}"#,
            ).with_header(Header::from_bytes("Content-Type", "application/json").unwrap())).unwrap();
        }
        upstream
    });
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    for status in [200, 200, 429] {
        let reply = client
            .post(proxy.url("/v1/chat/completions"))
            .header("Content-Type", "application/json")
            .send(&chat_request("gpt-4o", false))
            .unwrap();
        assert_eq!(reply.status(), status);
        body_text(reply);
    }
    assert!(provider.join().unwrap().try_recv().unwrap().is_none());
    drop(proxy);

    // The bundled discount reverses under these rates; even advice must reject the route.
    let routes = dir.join("routes.json");
    std::fs::write(&routes, r#"{"gpt-4o":"gpt-4.1"}"#).unwrap();
    let output = Command::new(bin())
        .args([
            "--upstream",
            &origin,
            "--insecure-upstream",
            "--no-env-proxy",
            "--bind",
            "127.0.0.1:0",
            "--idle-exit-secs",
            "1",
            "--model-routes",
        ])
        .arg(&routes)
        .env_remove("TOKENFOLD_CONFIG")
        .env("TOKENFOLD_CONFIG_DIR", &dir)
        .output()
        .unwrap();
    let error = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(5), "{error}");
    assert!(error.contains("lower-cost model routes"), "{error}");
    std::fs::remove_file(routes).unwrap();
    std::fs::remove_file(table).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn model_routes_advise_unless_enforced_and_charge_the_effective_model() {
    let routes = unique_temp_path("model_routes");
    std::fs::write(&routes, r#"{"gpt-4o":"gpt-4.1"}"#).unwrap();
    let chat = r#"{ "messages": [ {"role":"user","content":"private-route-message gpt-4o"} ], "model" : "gpt-4o" }"#;
    let responses = r#"{ "model" : "gpt-4o", "input":"private-route-message gpt-4o" }"#;
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    let linked =
        r#"{ "model" : "gpt-4o", "input":"followup", "previous_response_id":"resp_fixture" }"#;
    let cases = [
        ("/v1/chat/completions", chat, None, true),
        ("/v1/responses", responses, None, true),
        (
            "/v1/chat/completions",
            chat,
            Some("X-TokenFold-Bypass"),
            false,
        ),
        ("/v1/chat/completions", chat, Some("Signature"), false),
        ("/v1/responses", linked, None, false),
    ];
    for enforce in [false, true] {
        let (origin, received) = spawn_echo_upstream_for(cases.len());
        let mut args = vec![
            "--workers",
            "1",
            "--model-routes",
            routes.to_str().unwrap(),
            "--no-env-proxy",
        ];
        if enforce {
            args.push("--enforce-model-routes");
        }
        let proxy = ProxyProcess::start(&format!("http://{origin}"), &args);
        for (path, wire, header, eligible) in cases {
            let mut request = client
                .post(proxy.url(path))
                .header("Content-Type", "application/json");
            if let Some(header) = header {
                request = request.header(header, "true");
            }
            let reply = request.send(wire.as_bytes()).unwrap();
            assert_eq!(reply.status(), 200);
            body_text(reply);
            let expected = if enforce && eligible {
                wire.replace(r#""model" : "gpt-4o""#, r#""model" : "gpt-4.1""#)
            } else {
                wire.to_string()
            };
            assert_eq!(
                *received.lock().unwrap(),
                expected.as_bytes(),
                "{path}, enforce={enforce}, header={header:?}"
            );
        }
        let events = wait_for_events(&proxy, cases.len());
        assert_eq!(events.len(), cases.len());
        for event in &events[..2] {
            assert_eq!(
                event.model,
                Some(tokenfold_core::measurement::resolve_model(if enforce {
                    "gpt-4.1"
                } else {
                    "gpt-4o"
                }))
            );
        }
        let logs = proxy.stderr_snapshot();
        let action = if enforce { "enforce" } else { "advise" };
        assert_eq!(
            logs.matches(&format!("model_route action={action}"))
                .count(),
            2
        );
        assert!(!logs.contains("private-route-message"));
    }

    // This input fits the cap at the target's rate, but not at the source's rate.
    let body = chat.replace("private-route-message", &"a".repeat(1000));
    let (origin, received) = spawn_echo_upstream();
    let proxy = ProxyProcess::start(
        &format!("http://{origin}"),
        &[
            "--model-routes",
            routes.to_str().unwrap(),
            "--enforce-model-routes",
            "--budget-usd",
            "0.000600",
            "--no-env-proxy",
        ],
    );
    let reply = client
        .post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .send(body.as_bytes())
        .unwrap();
    assert_eq!(reply.status(), 200);
    assert_eq!(
        *received.lock().unwrap(),
        body.replace(r#""model" : "gpt-4o""#, r#""model" : "gpt-4.1""#)
            .as_bytes()
    );
    std::fs::remove_file(routes).unwrap();
}

#[test]
fn spend_budget_charges_reported_usage_across_credentials_and_handles_missing_usage() {
    const EXPENSIVE: &str =
        r#"{"usage":{"prompt_tokens":100000,"completion_tokens":100,"total_tokens":100100}}"#;
    const CHEAP: &str = r#"{"usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12}}"#;
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    for (basis, reply, allowed) in [
        ("block", EXPENSIVE, false),
        ("block", CHEAP, true),
        ("block", "{}", false),
        ("ignore", "{}", true),
        ("ignore", EXPENSIVE, false),
        ("count", EXPENSIVE, false),
        ("", EXPENSIVE, true),
    ] {
        let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let mut args = vec!["--workers", "1", "--no-env-proxy"];
        if !basis.is_empty() {
            args.extend([
                "--budget-usd",
                "0.01",
                "--budget-period",
                "hour",
                "--budget-estimated-basis",
                basis,
            ]);
        }
        let proxy = ProxyProcess::start(&format!("http://{}", upstream.server_addr()), &args);
        let provider = thread::spawn(move || {
            for _ in 0..=usize::from(allowed) {
                let request = upstream
                    .recv_timeout(Duration::from_secs(6))
                    .unwrap()
                    .unwrap();
                assert_eq!(request.url(), "/v1/chat/completions");
                request
                    .respond(Response::from_string(reply).with_header(
                        Header::from_bytes("Content-Type", "application/json").unwrap(),
                    ))
                    .unwrap();
            }
            upstream
        });
        let post = |model, credential: &str| {
            client
                .post(proxy.url("/v1/chat/completions"))
                .header("Content-Type", "application/json")
                .header("Authorization", credential)
                .send(&chat_request(model, false))
                .unwrap()
        };
        if basis == "block" {
            let unknown = post("unknown-unpriced-model", "Bearer private-budget-a");
            assert_eq!(unknown.status(), 429);
            assert!(!body_text(unknown).contains("private-budget"));
        }
        let first = post("gpt-4o", "Bearer private-budget-a");
        assert_eq!(first.status(), 200, "{basis}: {reply}");
        assert_eq!(body_text(first), reply);
        let events = wait_for_events(&proxy, 1);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].provider_usage.is_some(), reply != "{}");
        let next = post("gpt-4o", "Bearer private-budget-b");
        assert_eq!(
            next.status(),
            if allowed { 200 } else { 429 },
            "{basis}: {reply}"
        );
        assert!(!body_text(next).contains("private-budget"));
        let upstream = provider.join().unwrap();
        assert!(upstream.try_recv().unwrap().is_none());
        assert!(!proxy.stderr_snapshot().contains("private-budget"));
    }
}

#[test]
fn proxy_rate_limits_partition_credentials_and_charge_input_before_compression() {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", upstream.server_addr());
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    let limited = |response: ureq::http::Response<ureq::Body>| {
        assert_eq!(response.status(), 429);
        let retry = response.headers()["retry-after"]
            .to_str()
            .unwrap()
            .parse::<u64>()
            .unwrap();
        assert!((1..=60).contains(&retry));
        assert!(!body_text(response).contains("rate-private"));
    };

    let rpm = ProxyProcess::start(&origin, &["--no-env-proxy", "--rpm", "1"]);
    let credentials = [
        Some(("Authorization", "Bearer rate-private-a")),
        Some(("Authorization", "Bearer rate-private-b")),
        Some(("X-Api-Key", "rate-private-c")),
        None,
    ];
    let provider = thread::spawn(move || {
        for _ in credentials {
            let req = upstream
                .recv_timeout(Duration::from_secs(6))
                .unwrap()
                .unwrap();
            assert_eq!(req.url(), "/v1/models");
            req.respond(Response::from_string("{}")).unwrap();
        }
        upstream
    });
    for credential in credentials {
        let get = |path| {
            let mut request = client.get(rpm.url(path));
            if let Some((name, value)) = credential {
                request = request.header(name, value);
            }
            request.call().unwrap()
        };
        assert_eq!(get("/v1/models").status(), 200);
        limited(get("/v1/models/other"));
        assert_eq!(get("/health").status(), 200);
    }
    let upstream = provider.join().unwrap();
    assert!(upstream.try_recv().unwrap().is_none());
    let stats = body_text(client.get(rpm.url("/stats")).call().unwrap());
    assert!(!stats.contains("rate-private"));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&stats).unwrap()["process"]["upstream_429"],
        0
    );
    assert!(!rpm.stderr_snapshot().contains("rate-private"));

    // Exactly one uncompressed request fits, even though the upstream sees fewer bytes.
    let raw = serde_json::to_vec_pretty(&serde_json::json!({
        "model":"gpt-4.5-preview", "messages":[{"role":"user","content":"repeat this sentence. ".repeat(100)}]
    })).unwrap();
    let budget = raw.len().div_ceil(4).to_string();
    let tpm = ProxyProcess::start(
        &origin,
        &[LEGACY_ENVELOPE, &["--no-env-proxy", "--tpm", &budget]].concat(),
    );
    let provider = thread::spawn(move || {
        let mut req = upstream
            .recv_timeout(Duration::from_secs(6))
            .unwrap()
            .unwrap();
        let mut forwarded = Vec::new();
        req.as_reader().read_to_end(&mut forwarded).unwrap();
        req.respond(Response::from_string("{}")).unwrap();
        (upstream, forwarded)
    });
    let post = |body: &[u8]| {
        client
            .post(tpm.url("/v1/chat/completions"))
            .header("Content-Type", "application/json")
            .header("Authorization", "Bearer rate-private-a")
            .send(body)
            .unwrap()
    };
    assert_eq!(post(&raw).status(), 200);
    let (upstream, forwarded) = provider.join().unwrap();
    assert!(forwarded.len() + 4 < raw.len());
    limited(post(b"{}"));
    assert!(upstream.try_recv().unwrap().is_none());
    assert!(!tpm.stderr_snapshot().contains("rate-private"));
}

#[test]
fn quota_tracks_verified_fields_per_credential_without_exposing_upstream_metadata() {
    use serde_json::{Value, json};

    const CHAT: &str = "/v1/chat/completions?quota-uri-canary=private";
    const CLAUDE: &str = "/v1/messages?quota-uri-canary=private";
    const OPENAI_A: &[(&str, &str)] = &[
        ("x-ratelimit-limit-requests", "60"),
        ("x-ratelimit-remaining-requests", "0"),
        ("x-ratelimit-reset-requests", "6m0s"),
        ("x-ratelimit-limit-tokens", "100"),
        ("x-ratelimit-remaining-tokens", "101"),
    ];
    const OPENAI_B: &[(&str, &str)] = &[
        ("x-ratelimit-limit-requests", "51"),
        ("x-ratelimit-limit-requests", "52"),
        ("x-ratelimit-remaining-requests", "49"),
        ("x-ratelimit-reset-requests", "125ms"),
        ("x-ratelimit-limit-tokens", "+100"),
        ("x-ratelimit-limit-project-tokens", "600"),
        ("x-ratelimit-remaining-project-tokens", "500"),
    ];
    const ANTHROPIC: &[(&str, &str)] = &[
        ("anthropic-ratelimit-input-tokens-limit", "9000"),
        ("anthropic-ratelimit-input-tokens-remaining", "0"),
        (
            "anthropic-ratelimit-input-tokens-reset",
            "2026-12-12T07:15:00Z",
        ),
        ("anthropic-ratelimit-output-tokens-limit", "2000"),
        (
            "anthropic-ratelimit-output-tokens-reset",
            "private-reset-canary",
        ),
        ("anthropic-workspace-id", "private-workspace-canary"),
        ("Retry-After", "7"),
    ];
    const ANONYMOUS: &[(&str, &str)] = &[("x-ratelimit-remaining-requests", "999")];
    const RESPONSE: &str = r#"{ "fixture":"keep\/response" }"#;
    let cases = [
        (
            CHAT,
            Some(("Authorization", "Bearer quota-credential-a")),
            200,
            OPENAI_A,
        ),
        (
            CHAT,
            Some(("Authorization", "Bearer quota-credential-b")),
            200,
            OPENAI_B,
        ),
        (
            CLAUDE,
            Some(("X-Api-Key", "quota-credential-c")),
            429,
            ANTHROPIC,
        ),
        (CHAT, None, 200, ANONYMOUS),
    ];
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(
        &format!("http://{}", upstream.server_addr()),
        &["--no-env-proxy", "--no-compress"],
    );
    let provider = thread::spawn(move || {
        for (path, credential, status, fields) in cases {
            let mut request = upstream
                .recv_timeout(Duration::from_secs(6))
                .unwrap()
                .unwrap();
            assert_eq!(request.url(), path);
            if let Some((name, value)) = credential {
                assert!(
                    request
                        .headers()
                        .iter()
                        .any(|field| field.field.equiv(name) && field.value.as_str() == value)
                );
            }
            std::io::copy(request.as_reader(), &mut std::io::sink()).unwrap();
            let mut response = Response::from_string(RESPONSE).with_status_code(StatusCode(status));
            response.add_header(Header::from_bytes("Content-Type", "application/json").unwrap());
            for &(name, value) in fields {
                response.add_header(Header::from_bytes(name, value).unwrap());
            }
            request.respond(response).unwrap();
        }
    });
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .into();
    for (path, credential, status, _) in cases {
        let request = client
            .post(proxy.url(path))
            .header("Content-Type", "application/json");
        let request = if let Some((name, value)) = credential {
            request.header(name, value)
        } else {
            request
        };
        let response = request.send(br#"{"model":"quota-model-canary","messages":[{"role":"user","content":"quota-body-canary"}]}"#).unwrap();
        assert_eq!(response.status().as_u16(), status);
        if status == 429 {
            assert_eq!(response.headers()["retry-after"], "7");
        }
        assert_eq!(body_text(response), RESPONSE);
    }
    provider.join().unwrap();

    let get_json = |path: &str| -> Value {
        let response = client.get(proxy.url(path)).call().unwrap();
        assert_eq!(response.status(), 200, "{path}");
        assert_eq!(response.headers()["cache-control"], "no-store", "{path}");
        let raw = body_text(response);
        for private in [
            "quota-credential",
            "quota-uri-canary",
            "private-workspace",
            "private-reset",
            "quota-model",
            "quota-body",
            "billing",
            "estimated",
        ] {
            if matches!(private, "billing" | "estimated") && path == "/stats" {
                continue;
            }
            assert!(
                !raw.contains(private),
                "disallowed quota metadata: {private}"
            );
        }
        serde_json::from_str(&raw).unwrap()
    };
    let quota = get_json("/quota");
    let rows = quota["snapshots"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    let openai_a = rows
        .iter()
        .find(|row| row["requests"]["remaining"] == 0)
        .unwrap();
    assert_eq!(openai_a["family"], "openai");
    assert_eq!(
        openai_a["requests"],
        json!({"limit":60,"remaining":0,"reset_after_ms":360_000})
    );
    assert_eq!(openai_a["tokens"], json!({"limit":100}));
    let openai_b = rows
        .iter()
        .find(|row| row["requests"]["remaining"] == 49)
        .unwrap();
    assert_eq!(
        openai_b["requests"],
        json!({"remaining":49,"reset_after_ms":125})
    );
    assert!(openai_b.get("tokens").is_none());
    assert_eq!(
        openai_b["project_tokens"],
        json!({"limit":600,"remaining":500})
    );
    let anthropic = rows
        .iter()
        .find(|row| row["family"] == "anthropic")
        .unwrap();
    assert_eq!(
        anthropic["input_tokens"],
        json!({"limit":9000,"remaining":0,"reset_at":"2026-12-12T07:15:00Z"})
    );
    assert_eq!(anthropic["output_tokens"], json!({"limit":2000}));
    assert_eq!(
        get_json("/stats")["quota"],
        json!({"snapshots":3,"by_family":{"anthropic":1,"openai":2}})
    );
    assert_eq!(
        client
            .get(proxy.url("/quota"))
            .header("Origin", "https://other.invalid")
            .call()
            .unwrap()
            .status(),
        403
    );
}

#[test]
fn quota_uses_terminal_retry_headers_and_observes_them_before_sse_eof() {
    use serde_json::{Value, json};
    const EARLY: &[u8] = b"data: {\"early\":true}\n\n";
    const LATE: &[u8] = b"data: [DONE]\n\n";
    const REQUEST: &[u8] =
        br#"{"model":"gpt-4o","stream":true,"messages":[{"role":"user","content":"hi"}]}"#;
    let origin = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(
        &format!("http://{}", origin.server_addr()),
        &[
            "--no-env-proxy",
            "--no-compress",
            "--workers",
            "2",
            "--retry-max-attempts",
            "1",
        ],
    );
    let (send_end, release) = std::sync::mpsc::channel();
    let provider = thread::spawn(move || {
        let receive_post = || {
            let mut request = origin
                .recv_timeout(Duration::from_secs(6))
                .unwrap()
                .unwrap();
            let mut body = Vec::new();
            request.as_reader().read_to_end(&mut body).unwrap();
            assert_eq!(body, REQUEST);
            request.into_writer()
        };
        let mut first = receive_post();
        first.write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nX-RateLimit-Limit-Tokens: 999\r\nX-RateLimit-Remaining-Requests: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        first.flush().unwrap();
        // Keep the first socket alive until the proxy reads the status and retries.
        let mut second = receive_post();
        drop(first);
        second.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nX-RateLimit-Remaining-Requests: 8\r\n\r\n").unwrap();
        for chunk in [EARLY, LATE] {
            write!(second, "{:x}\r\n", chunk.len()).unwrap();
            second.write_all(chunk).unwrap();
            second.write_all(b"\r\n").unwrap();
            second.flush().unwrap();
            if chunk == EARLY && release.recv_timeout(Duration::from_secs(8)).is_err() {
                return;
            }
        }
        second.write_all(b"0\r\n\r\n").unwrap();
        second.flush().unwrap();
    });
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .into();
    let response = client
        .post(proxy.url("/v1/chat/completions"))
        .header("Authorization", "Bearer quota-sse-fixture-key")
        .header("Content-Type", "application/json")
        .send(REQUEST)
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["x-ratelimit-remaining-requests"], "8");
    let mut stream = response.into_body().into_reader();
    let mut early = vec![0; EARLY.len()];
    stream.read_exact(&mut early).unwrap();
    assert_eq!(early, EARLY);
    let quota = client.get(proxy.url("/quota")).call().unwrap();
    assert_eq!(quota.status(), 200, "quota must be visible before body EOF");
    let quota: Value = serde_json::from_str(&body_text(quota)).unwrap();
    let rows = quota["snapshots"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["requests"], json!({"remaining":8}));
    assert!(
        rows[0].get("tokens").is_none(),
        "retry intermediate headers aren't observations"
    );
    send_end.send(()).unwrap();
    let mut late = Vec::new();
    stream.read_to_end(&mut late).unwrap();
    assert_eq!(late, LATE);
    provider.join().unwrap();
}

#[test]
fn metrics_queue_depth_counts_only_waiting_requests_and_returns_to_zero() {
    let proxy = ProxyProcess::start(
        "http://127.0.0.1:1",
        &["--stateless", "--workers", "1", "--queue-capacity", "2"],
    );
    // The 100 proves admission. Hold each upload until both are queued so the
    // only worker must render the first scrape before taking the second.
    let reserve = || {
        let mut socket = TcpStream::connect(&proxy.addr).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        socket.write_all(b"GET /metrics HTTP/1.1\r\nHost: localhost\r\nContent-Length: 1\r\nExpect: 100-continue\r\n\r\n").unwrap();
        let mut interim = [0; b"HTTP/1.1 100 Continue\r\n\r\n".len()];
        socket.read_exact(&mut interim).unwrap();
        assert_eq!(&interim, b"HTTP/1.1 100 Continue\r\n\r\n");
        BufReader::new(socket)
    };
    for (mut client, depth) in [reserve(), reserve()].into_iter().zip([1, 0]) {
        client.get_mut().write_all(b"x").unwrap();
        let (status, _, body) = framed_response(&mut client, "queue metrics", 16 * 1024);
        assert!(status.starts_with("HTTP/1.1 200 "), "{status}");
        let metrics = String::from_utf8(body).unwrap();
        let sample = format!("tokenfold_proxy_queue_depth {depth}");
        assert!(
            metrics
                .lines()
                .any(|line| line == "# TYPE tokenfold_proxy_queue_depth gauge")
        );
        assert!(metrics.lines().any(|line| line == sample), "{metrics}");
    }
}

#[test]
fn metrics_scrapes_report_cumulative_histograms_without_forwarding_or_counting_scrapes() {
    let (upstream, received) = spawn_echo_upstream();
    let mut flags = LEGACY_ENVELOPE.to_vec();
    flags.extend(["--workers", "1", "--no-env-proxy"]);
    let proxy = ProxyProcess::start(&format!("http://{upstream}"), &flags);
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(10)))
        .http_status_as_error(false)
        .build()
        .into();
    let scrape = || {
        let response = client
            .get(proxy.url("/metrics?scrape=private-fixture"))
            .call()
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(
            response.headers()["content-type"],
            "text/plain; version=0.0.4"
        );
        let body = body_text(response);
        assert!(body.ends_with('\n'));
        assert!(!body.contains("private-fixture"));
        body
    };
    let sample = |body: &str, name: &str| {
        let prefix = format!("{name} ");
        body.lines()
            .find_map(|line| line.strip_prefix(&prefix))
            .unwrap_or_else(|| panic!("missing metric {name}"))
            .parse::<f64>()
            .unwrap()
    };
    let assert_histogram = |body: &str, name: &str, expected: u64| {
        assert!(
            body.lines()
                .any(|line| line == format!("# TYPE {name} histogram"))
        );
        let prefix = format!("{name}_bucket{{le=\"");
        let buckets: Vec<_> = body
            .lines()
            .filter_map(|line| line.strip_prefix(&prefix))
            .map(|bucket| {
                let (limit, count) = bucket.split_once("\"} ").unwrap();
                (limit, count.parse::<u64>().unwrap())
            })
            .collect();
        assert!(buckets.len() >= 3, "{name}: {buckets:?}");
        assert_eq!(buckets.last(), Some(&("+Inf", expected)));
        assert!(buckets.windows(2).all(|pair| pair[0].1 <= pair[1].1));
        let limits: Vec<_> = buckets[..buckets.len() - 1]
            .iter()
            .map(|(limit, _)| limit.parse::<f64>().unwrap())
            .collect();
        assert!(
            limits
                .iter()
                .all(|limit| limit.is_finite() && *limit >= 0.0)
        );
        assert!(limits.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(sample(body, &format!("{name}_count")), expected as f64);
        sample(body, &format!("{name}_sum"))
    };
    let families = [
        "tokenfold_proxy_request_duration_seconds",
        "tokenfold_proxy_local_transform_duration_seconds",
        "tokenfold_proxy_local_token_savings_ratio",
    ];
    let before = scrape();
    assert!(received.lock().unwrap().is_empty());
    assert_eq!(
        sample(&before, "tokenfold_proxy_requests_processed_total"),
        0.0
    );
    assert_eq!(sample(&before, "tokenfold_proxy_queue_rejected_total"), 0.0);
    for family in families {
        assert_eq!(assert_histogram(&before, family, 0), 0.0);
    }

    let raw = serde_json::to_vec_pretty(&serde_json::json!({
        "model":"gpt-4.1",
        "messages":[{"role":"user","content":"private-fixture ".repeat(100)}]
    }))
    .unwrap();
    let response = client
        .post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .send(&raw)
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(body_text(response), r#"{"echo":true}"#);
    assert!(received.lock().unwrap().len() < raw.len());
    let events = wait_for_events(&proxy, 1);
    let event = events.first().expect("provider attempt was measured");
    assert!(event.estimator.as_ref().unwrap().is_exact);
    let tokens_before = event.local_before_tokens.unwrap();
    let tokens_after = event.local_after_tokens.unwrap();
    assert!(tokens_before > tokens_after);
    let expected_savings = (tokens_before - tokens_after) as f64 / tokens_before as f64;

    // One worker makes the scrape follow completed request accounting without any sleeps.
    let after = scrape();
    assert_eq!(
        sample(&after, "tokenfold_proxy_requests_processed_total"),
        1.0
    );
    assert_eq!(sample(&after, "tokenfold_proxy_queue_rejected_total"), 0.0);
    for family in families {
        assert!(assert_histogram(&after, family, 1) > 0.0);
    }
    assert_eq!(
        sample(&after, "tokenfold_proxy_local_token_savings_ratio_sum"),
        expected_savings
    );
    assert_eq!(scrape(), after);
    for (header, value, status) in [
        ("Origin", "http://unlisted.invalid", 403),
        ("Host", "unlisted.invalid", 421),
    ] {
        let response = client
            .get(proxy.url("/metrics"))
            .header(header, value)
            .call()
            .unwrap();
        assert_eq!(response.status(), status);
    }
    assert_eq!(
        client
            .get(proxy.url("/metrics/not-a-route"))
            .call()
            .unwrap()
            .status(),
        404
    );
}

#[test]
fn metrics_savings_exclude_exact_observations_and_applied_estimates() {
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .into();
    let mut body = chat_with_one_tool_result();
    body["model"] = "gpt-4.1".into();
    let compact_tool = body["messages"][2]["content"].as_str().unwrap();
    let tool: serde_json::Value = serde_json::from_str(compact_tool).unwrap();
    body["messages"][2]["content"] = serde_json::to_string_pretty(&tool).unwrap().into();
    let raw = serde_json::to_vec_pretty(&body).unwrap();

    let mut savings_counts = Vec::new();
    for observe in [false, true] {
        let (upstream, received) = spawn_echo_upstream();
        let mut flags = vec!["--workers", "1", "--no-env-proxy"];
        if observe {
            flags.extend(LEGACY_ENVELOPE);
            flags.push("--observe");
        } else {
            flags.extend(["--observations", "--observation-min-content-bytes", "0"]);
        }
        let proxy = ProxyProcess::start(&format!("http://{upstream}"), &flags);
        let forwarded = client
            .post(proxy.url("/v1/chat/completions"))
            .header("Content-Type", "application/json")
            .send(&raw)
            .unwrap();
        assert_eq!(body_text(forwarded), r#"{"echo":true}"#);
        let events = wait_for_events(&proxy, 1);
        let event = &events[0];
        assert_eq!(event.estimator.as_ref().unwrap().is_exact, observe);
        assert!(event.local_transform_micros.is_some());
        let before = event.local_before_tokens.unwrap();
        let after = event.local_after_tokens.unwrap();
        assert!(before > 0);
        if observe {
            assert_eq!(event.status.as_deref(), Some("observed"));
            assert!(event.projected_saved_tokens.unwrap() > 0);
            assert_eq!(after, before);
            assert_eq!(*received.lock().unwrap(), raw);
        } else {
            assert!(after < before);
            assert!(received.lock().unwrap().len() < raw.len());
        }

        let scrape = body_text(client.get(proxy.url("/metrics")).call().unwrap());
        assert!(
            scrape
                .lines()
                .any(|line| line == "tokenfold_proxy_local_transform_duration_seconds_count 1")
        );
        savings_counts.push(
            scrape
                .lines()
                .find_map(|line| {
                    line.strip_prefix("tokenfold_proxy_local_token_savings_ratio_count ")
                })
                .unwrap()
                .parse::<u64>()
                .unwrap(),
        );
    }
    assert_eq!(savings_counts, [0, 0], "applied heuristic, exact observe");
}

fn sample_ledger_record() -> tokenfold_core::stats::LedgerRecord {
    tokenfold_core::stats::LedgerRecord {
        request_id: "tc-proxytest1".to_string(),
        timestamp: "2026-01-01T00:00:00Z".to_string(),
        surface: "cli".to_string(),
        format: "plain_text".to_string(),
        preset: "balanced".to_string(),
        status: "compressed".to_string(),
        original_tokens: 1000,
        compressed_tokens: 600,
        saved_tokens: 400,
        savings_pct: 40.0,
        bypass_reason: None,
        project_hash: None,
        ..Default::default()
    }
}

#[test]
fn stats_separate_admission_and_worker_refusals_from_terminal_rate_limits() {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{}", upstream.server_addr()),
        &["--workers", "1", "--no-env-proxy"],
        &[("TOKENFOLD_ANALYTICS_ENABLED", "false")],
    );
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    let stats = || {
        let response = client.get(proxy.url("/stats")).call().unwrap();
        assert_eq!(response.headers()["cache-control"], "no-store");
        let text = body_text(response);
        assert!(!text.contains("private"));
        serde_json::from_str::<serde_json::Value>(&text).unwrap()
    };
    let rejected = client
        .get(proxy.url("/v1/models"))
        .header("Host", "private.invalid")
        .call()
        .unwrap();
    assert_eq!(rejected.status(), 421);
    assert_eq!(stats()["process"]["refused_locally"], 1);
    let rejected = client
        .post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Target-Tokens", "private-invalid")
        .send(b"{}")
        .unwrap();
    assert_eq!(rejected.status(), 400);
    let local = stats();
    assert_eq!(local["process"]["refused_locally"], 2);
    assert_eq!(local["process"]["upstream_429"], 0);
    assert_eq!(local["process"]["queue_depth"], 0);
    let provider = thread::spawn(move || {
        let req = upstream
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(req.url(), "/v1/models");
        req.respond(Response::from_string("private").with_status_code(StatusCode(429)))
            .unwrap();
    });
    let limited = client.get(proxy.url("/v1/models")).call().unwrap();
    assert_eq!(limited.status(), 429);
    assert_eq!(body_text(limited), "private");
    provider.join().unwrap();
    let after = stats();
    assert_eq!(after["ledger_status"], "disabled");
    assert_eq!(after["process"]["refused_locally"], 2);
    assert_eq!(after["process"]["upstream_429"], 1);
    assert_eq!(after["process"]["requests_processed"], 2);
    assert_eq!(after["lifetime"]["requests"], 0);
}

#[test]
fn stats_reset_requires_token_and_confirmation_and_invalidates_pending_turns() {
    use tokenfold_core::stats::{LedgerStore, format_unix_timestamp, now_unix};
    const TOKEN: &str = "unit-test-token";
    const RESET: &str = "/stats/reset";
    const YES: &str = r#"{"confirm":true}"#;
    let ledger = unique_temp_path("stats_reset").with_extension("db");
    let store = LedgerStore::new(&ledger);
    let mut row = sample_ledger_record();
    row.timestamp = format_unix_timestamp(now_unix());
    store.append(&row).unwrap();
    let start = |enabled, configured| {
        let mut env = vec![
            ("TOKENFOLD_ANALYTICS_ENABLED", enabled),
            ("TOKENFOLD_ANALYTICS_LEDGER_DB", ledger.to_str().unwrap()),
        ];
        if configured {
            env.push(("TOKENFOLD_PROXY_TOKEN", TOKEN));
        }
        ProxyProcess::start_with_env("https://example.invalid", &[], &env)
    };
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    let post = |proxy: &ProxyProcess, path: &str, token: Option<&str>, body: &str| {
        let mut request = client
            .post(proxy.url(path))
            .header("Content-Type", "application/json");
        if let Some(token) = token {
            request = request.header("X-TokenFold-Proxy-Token", token);
        }
        request.send(body.as_bytes()).unwrap()
    };
    assert_eq!(
        post(&start("true", false), RESET, Some(TOKEN), YES).status(),
        401
    );
    assert_eq!(
        post(&start("false", true), RESET, Some(TOKEN), YES).status(),
        403
    );
    let proxy = start("true", true);
    for token in [None, Some("wrong-token")] {
        assert_eq!(post(&proxy, RESET, token, YES).status(), 401);
    }
    for invalid in [
        "{",
        "{}",
        r#"{"confirm":false}"#,
        r#"{"confirm":"true"}"#,
        r#"{"confirm":true,"extra":1}"#,
        r#"{"confirm":false,"confirm":true}"#,
    ] {
        assert_eq!(post(&proxy, RESET, Some(TOKEN), invalid).status(), 400);
    }
    assert_eq!(
        post(&proxy, "/stats/reset?confirm=true", Some(TOKEN), YES).status(),
        400
    );
    assert_eq!(store.read_all().unwrap(), [row]);
    let compressed = post(
        &proxy,
        "/v1/compress",
        Some(TOKEN),
        r#"{"content":"pending"}"#,
    );
    let value: serde_json::Value = serde_json::from_str(&body_text(compressed)).unwrap();
    let usage = serde_json::json!({
        "turn_id": value["turn_id"].as_str().unwrap(),
        "provider_usage": {"prompt_tokens": 10}
    });
    let original = std::fs::read(&ledger).unwrap();
    std::fs::write(&ledger, b"not a ledger").unwrap();
    assert_eq!(post(&proxy, RESET, Some(TOKEN), YES).status(), 409);
    assert_eq!(std::fs::read(&ledger).unwrap(), b"not a ledger");
    std::fs::write(&ledger, original).unwrap();
    for removed in [1, 0] {
        let response = post(&proxy, RESET, Some(TOKEN), YES);
        assert_eq!(response.status(), 200);
        let body: serde_json::Value = serde_json::from_str(&body_text(response)).unwrap();
        assert_eq!(body, serde_json::json!({"removed": removed}));
        if removed == 1 {
            assert_eq!(
                post(&proxy, "/v1/usage", Some(TOKEN), &usage.to_string()).status(),
                404
            );
        }
        assert!(store.read_all().unwrap().is_empty());
    }
    drop(proxy);
    std::fs::remove_file(ledger.with_extension("db.lock")).ok();
    std::fs::remove_file(ledger).unwrap();
}

#[test]
fn stats_history_is_private_windowed_and_aggregate_only() {
    use tokenfold_core::stats::{LedgerStore, format_unix_timestamp, now_unix};
    let ledger = unique_temp_path("history").with_extension("db");
    let store = LedgerStore::new(&ledger);
    let now = now_unix();
    for age in [60, 7200, 31 * 86400] {
        let mut row = sample_ledger_record();
        row.timestamp = format_unix_timestamp(now - age);
        row.request_id = format!("private-{age}");
        store.append(&row).unwrap();
    }
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let start = |enabled| {
        ProxyProcess::start_with_env(
            "https://example.invalid",
            &[],
            &[
                ("TOKENFOLD_ANALYTICS_ENABLED", enabled),
                ("TOKENFOLD_ANALYTICS_LEDGER_DB", ledger.to_str().unwrap()),
            ],
        )
    };
    let proxy = start("true");
    let get = |path: &str, status: u16| {
        let response = client.get(proxy.url(path)).call().unwrap();
        assert_eq!(response.status(), status);
        assert_eq!(response.headers()["cache-control"], "no-store");
        let text = body_text(response);
        assert!(!text.contains("private"));
        serde_json::from_str::<serde_json::Value>(&text).unwrap()
    };
    let stats: serde_json::Value = serde_json::from_str(&body_text(
        client.get(proxy.url("/stats?window=1h")).call().unwrap(),
    ))
    .unwrap();
    assert_eq!(stats["requests"], 1);
    assert_eq!(stats["ledger_status"], "available");
    assert_eq!(
        stats["lifetime"],
        serde_json::json!({
            "requests":3, "raw_tokens":3000, "compressed_tokens":1800, "saved_tokens":1200
        })
    );
    for (key, label) in [("by_client", "cli"), ("by_model", "unknown")] {
        assert_eq!(
            stats[key],
            serde_json::json!([{
                "label":label, "requests":1, "raw_tokens":1000, "compressed_tokens":600, "saved_tokens":400
            }])
        );
    }
    let daily = get("/stats-history", 200);
    assert_eq!(
        daily
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["requests"].as_u64().unwrap())
            .sum::<u64>(),
        2
    );
    assert_eq!(
        get("/stats-history?since=1h", 200),
        serde_json::json!([{
            "date": &format_unix_timestamp(now - 60)[..10], "requests": 1,
            "raw_tokens": 1000, "compressed_tokens": 600, "saved_tokens": 400
        }])
    );
    get("/stats-history?since=private", 400);
    get("/stats-history?since=1h&since=1d", 400);
    assert_eq!(
        client
            .get(proxy.url("/stats-history/other"))
            .call()
            .unwrap()
            .status(),
        404
    );
    let disabled = start("false");
    let response = client.get(disabled.url("/stats-history")).call().unwrap();
    assert_eq!(body_text(response), "[]");
    std::fs::remove_file(ledger).ok();
}

#[test]
fn stats_route_returns_a_valid_stats_summary_from_the_ledger() {
    let ledger_path = unique_temp_path("stats_ledger").with_extension("db");
    tokenfold_core::stats::LedgerStore::new(&ledger_path)
        .append(&sample_ledger_record())
        .unwrap();
    let config_path = ledger_path.with_extension("toml");
    std::fs::write(
        &config_path,
        format!(
            "[analytics]\nenabled = true\nledger_db = '{}'\n",
            ledger_path.display()
        ),
    )
    .unwrap();

    let proxy = ProxyProcess::start_with_env(
        "https://example.invalid",
        &["--config", config_path.to_str().unwrap()],
        &[("TOKENFOLD_ANALYTICS_ENABLED", "")],
    );

    let mut response = ureq::get(proxy.url("/stats?scope=project")).call().unwrap();
    assert_eq!(response.status(), 200);
    let mut text = String::new();
    response
        .body_mut()
        .as_reader()
        .read_to_string(&mut text)
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["schema_version"], "1.0");
    assert_eq!(value["scope"], "project");
    assert_eq!(value["requests"], 1);
    assert_eq!(value["raw_tokens"], 1000);
    assert_eq!(value["compressed_tokens"], 600);
    // No raw payload text ever enters the summary.
    assert!(!text.contains("hello world"));

    std::fs::remove_file(&ledger_path).ok();
    std::fs::remove_file(ledger_path.with_extension("db.lock")).ok();
    std::fs::remove_file(config_path).ok();
}

#[test]
fn retrieve_stats_route_returns_retrieval_counters_without_raw_originals() {
    let ledger_path = unique_temp_path("retrieve_stats_ledger").with_extension("db");
    tokenfold_core::stats::LedgerStore::new(&ledger_path)
        .append(&sample_ledger_record())
        .unwrap();
    let ledger_path_str = ledger_path.to_string_lossy().to_string();

    let proxy = ProxyProcess::start_with_env(
        "https://example.invalid",
        &[],
        &[
            ("TOKENFOLD_ANALYTICS_LEDGER_DB", &ledger_path_str),
            ("TOKENFOLD_ANALYTICS_ENABLED", "true"),
        ],
    );

    let mut response = ureq::get(proxy.url("/v1/retrieve/stats")).call().unwrap();
    assert_eq!(response.status(), 200);
    let mut text = String::new();
    response
        .body_mut()
        .as_reader()
        .read_to_string(&mut text)
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["schema_version"], "1.0");
    assert!(value.get("retrieval").is_some());
    assert!(value["retrieval"].get("markers").is_some());

    std::fs::remove_file(&ledger_path).ok();
    std::fs::remove_file(ledger_path.with_extension("db.lock")).ok();
}

#[test]
fn retrieval_stats_count_only_completed_authorized_resolutions() {
    use serde_json::{Value, json};
    use tokenfold_core::retrieval_store::RetrievalStore;

    let root = unique_temp_path("retrieval_activity");
    let store = RetrievalStore::filesystem(&root);
    let live = store.store(b"parser original", "mine", None).unwrap();
    let expired = store.store(b"expired original", "mine", Some(0)).unwrap();
    let too_large = store.store(&[b'a'; 65], "mine", None).unwrap();
    let proxy = ProxyProcess::start_with_env(
        "https://example.invalid",
        &["--retrieval-store-path", root.to_str().unwrap()],
        &[
            ("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES", "mine"),
            ("TOKENFOLD_RETRIEVAL_MAX_RESTORE_BYTES", "64"),
        ],
    );
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let stats = |path| {
        serde_json::from_str::<Value>(&body_text(client.get(proxy.url(path)).call().unwrap()))
            .unwrap()["retrieval"]
            .clone()
    };
    let get = |hash, namespace| {
        client
            .get(proxy.url(&format!("/v1/retrieve/{hash}")))
            .header("X-TokenFold-Retrieve-Store", namespace)
            .call()
            .unwrap()
            .status()
            .as_u16()
    };
    assert_eq!(
        stats("/v1/retrieve/stats"),
        json!({"markers":0,"hits":0,"misses":0,"expired":0})
    );
    assert_eq!(get(&live.hash, "mine"), 200);
    assert_eq!(get(&expired.hash, "mine"), 410);
    assert_eq!(get(&live.hash, "other"), 403);
    assert_eq!(get(&too_large.hash, "mine"), 413);
    let miss = client
        .post(proxy.url("/v1/retrieve"))
        .header("X-TokenFold-Retrieve-Store", "mine")
        .header("Content-Type", "application/json")
        .send(
            json!({"hash":live.hash,"query":"querycanary"})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    assert_eq!(miss.status(), 404);
    let missing = "0".repeat(64);
    assert_eq!(get(&missing, "mine"), 404);
    let measured = json!({"markers":0,"hits":1,"misses":2,"expired":1});
    assert_eq!(stats("/v1/retrieve/stats"), measured);
    assert_eq!(stats("/stats"), measured);
    assert_eq!(
        stats("/stats?window=1h"),
        json!({"markers":0,"hits":0,"misses":0,"expired":0})
    );
    let logs = proxy.stderr_snapshot();
    assert!(!logs.contains("parser original"));
    assert!(!logs.contains("querycanary"));
    assert!(!logs.contains(&live.hash));
    drop(proxy);
    std::fs::remove_dir_all(root).unwrap();
}

// ---- measurement events: exactly one terminal event per provider attempt ----

/// Polls the proxy's stderr until `expected` measurement events have arrived. Any stderr line
/// that claims to be an event must parse, so a schema drift fails loudly here.
fn wait_for_events(proxy: &ProxyProcess, expected: usize) -> Vec<MeasurementEvent> {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let events = proxy
            .stderr_snapshot()
            .lines()
            .filter_map(tokenfold_core::measurement::parse_event_line)
            .collect::<Result<Vec<MeasurementEvent>, _>>()
            .expect("every emitted measurement line must parse");
        if events.len() >= expected || std::time::Instant::now() > deadline {
            return events;
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn wait_for_attempt_log(path: &std::path::Path, expected: usize) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let contents = std::fs::read_to_string(path).unwrap();
        if contents.ends_with('\n') && contents.lines().count() >= expected {
            return contents;
        }
        assert!(
            Instant::now() < deadline,
            "expected {expected} persisted attempt lines"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn wait_for_receipt(path: &std::path::Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match std::fs::read_to_string(path) {
            Ok(raw) => return raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(25));
            }
            Err(err) => panic!("receipt publication failed: {err}"),
        }
    }
}

fn body_text(mut response: ureq::http::Response<ureq::Body>) -> String {
    let mut text = String::new();
    response
        .body_mut()
        .as_reader()
        .read_to_string(&mut text)
        .unwrap();
    text
}

#[test]
fn provider_events_count_isolated_source_blocks_without_logging_their_contents() {
    let system = r#"{"role":"system","content":"private-block-system"}"#;
    let user = r#"{"role":"user", "content":"private-block-\u0061"}"#;
    let assistant = r#"{"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{"name":"private-block-tool","arguments":"{}"}}]}"#;
    let result = r#"{"role":"tool","tool_call_id":"call_1","content":"private-block-result"}"#;
    let tools = r#"[{ "type":"function", "function":{"name":"private-block-tool"}}]"#;
    let body = format!(
        r#"{{"model":"gpt-4.1","messages":[{system}, {user}, {assistant}, {result}, {user}],"tools":{tools}}}"#
    );
    let ambiguous =
        r#"{"messages":[{"role":"user","role":"assistant","content":"private-block-duplicate"}]}"#;
    let large = body.replace("private-block-system", &"x".repeat(128 * 1024));
    let cases = [body.as_str(), ambiguous, large.as_str()];
    let (addr, received) = spawn_echo_upstream_for(cases.len());
    let proxy = ProxyProcess::start(&format!("http://{addr}"), &["--workers", "1"]);
    for input in cases {
        let response = ureq::post(proxy.url("/v1/chat/completions"))
            .header("Content-Type", "application/json")
            .send(input.as_bytes())
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(received.lock().unwrap().as_slice(), input.as_bytes());
    }
    let events = wait_for_events(&proxy, cases.len());
    assert_eq!(events.len(), cases.len());
    let blocks = events[0].blocks.as_ref().unwrap();
    assert_eq!(blocks.len(), 5);
    for (kind, span, copies) in [
        ("system", system, 1),
        ("user", user, 2),
        ("assistant", assistant, 1),
        ("tool_results", result, 1),
        ("tool_definitions", tools, 1),
    ] {
        assert_eq!(
            blocks[kind].tokens,
            (span.len().div_ceil(4) * copies) as u64
        );
        assert!(!blocks[kind].exact);
    }
    assert!(events[1..].iter().all(|event| event.blocks.is_none()));
    assert!(!proxy.stderr_snapshot().contains("private-block-"));
}

#[test]
fn observe_reports_only_unambiguous_secret_free_wire_prefixes() {
    let cases = [
        (
            "/v1/chat/completions",
            r#"{ "model":"gpt-4o","messages":[{"role":"system","content":"one"}, {"role":"system","content":"private-prefix-two"}"#,
            r#",{"role":"user","content":"question"}]}"#,
            true,
        ),
        (
            "/v1/responses",
            r#"{"model":"gpt-4o","instructions": "private-prefix-guide""#,
            r#","input":"question"}"#,
            true,
        ),
        (
            "/v1/messages",
            r#"{"model":"claude-test","system":[{"type":"text", "text":"private-prefix-guide"}]"#,
            r#","messages":[{"role":"user","content":"question"}]}"#,
            true,
        ),
        (
            "/v1beta/models/gemini-2.5-flash:generateContent",
            r#"{"systemInstruction":{"parts":[{"text":"private-prefix-guide"}]}"#,
            r#","contents":[{"role":"user","parts":[{"text":"question"}]}]}"#,
            true,
        ),
        (
            "/v1/responses",
            r#"{"model":"gpt-4o","instructions":"private-prefix-one","instructions":"private-prefix-two""#,
            r#","input":"question"}"#,
            false,
        ),
        (
            "/v1/responses",
            r#"{"model":"gpt-4o","instructions":"sk-proj-synthetic_frozen_prefix_never_a_key""#,
            r#","input":"question"}"#,
            false,
        ),
    ];
    let (addr, _) = spawn_echo_upstream_for(cases.len());
    let proxy = ProxyProcess::start(
        &format!("http://{addr}"),
        &[
            "--workers",
            "1",
            "--observe",
            "--upstream-provider",
            "gemini",
        ],
    );
    for (path, prefix, suffix, _) in cases {
        ureq::post(proxy.url(path))
            .header("Content-Type", "application/json")
            .send(format!("{prefix}{suffix}").as_bytes())
            .unwrap();
    }
    let events = wait_for_events(&proxy, cases.len());
    assert_eq!(events.len(), cases.len());
    for (event, (path, prefix, _, safe)) in events.iter().zip(cases) {
        assert_eq!(
            event.stable_prefix_sha256,
            safe.then(|| tokenfold_core::retrieval_store::hex_sha256(prefix.as_bytes())),
            "{path}"
        );
        assert_eq!(event.prefix_alignment, safe.then_some(1.0), "{path}");
    }
    let log = proxy.stderr_snapshot();
    assert!(!log.contains("private-prefix-"));
    assert!(!log.contains("synthetic_frozen_prefix"));
}

#[test]
fn observe_counts_provider_source_blocks_in_stable_and_token_modes() {
    check_observed_blocks(spawn_echo_upstream_for);
}

#[test]
#[cfg_attr(
    windows,
    ignore = "raw close gate: run explicitly in hosted Windows debug and distribution qualification"
)]
fn observed_blocks_survive_immediate_upstream_close() {
    check_observed_blocks(|requests| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let received = Arc::new(Mutex::new(Vec::new()));
        let captured = received.clone();
        thread::spawn(move || {
            for _ in 0..requests {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let (_, _, body) =
                    small_framed_response(&mut BufReader::new(&stream), "observed request");
                *captured.lock().unwrap() = body;
                stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 13\r\nConnection: close\r\n\r\n").unwrap();
                stream.write_all(br#"{"echo":true}"#).unwrap();
            }
        });
        (addr, received)
    });
}

fn check_observed_blocks(upstream: impl Fn(usize) -> (String, Arc<Mutex<Vec<u8>>>)) {
    let system = r#"{"role":"system","content":"guide"}"#;
    let user = r#"{"role":"user", "content":"private-block-query"}"#;
    let instructions = r#""follow the guide""#;
    let input = r#""private-block-query""#;
    let text = r#"{"type":"text","text":"question"}"#;
    let result =
        r#"{"type":"tool_result","tool_use_id":"call_1","content":"private-block-result"}"#;
    let thought = r#"{"thought":true,"text":"private-block-reasoning"}"#;
    let answer = r#"{"text":"answer"}"#;
    let cases = [
        (
            "/v1/chat/completions",
            format!(r#"{{"model":"gpt-4o","messages":[{system}, {user}]}}"#),
            [("system", system), ("user", user)],
        ),
        (
            "/v1/responses",
            format!(r#"{{"model":"gpt-4o","instructions":{instructions},"input":{input}}}"#),
            [("system", instructions), ("user", input)],
        ),
        (
            "/v1/messages",
            format!(
                r#"{{"model":"claude-test","messages":[{{"role":"user","content":[{text}, {result}]}}]}}"#
            ),
            [("user", text), ("tool_results", result)],
        ),
        (
            "/v1beta/models/gemini-2.5-flash:generateContent",
            format!(r#"{{"contents":[{{"role":"model","parts":[{thought}, {answer}]}}]}}"#),
            [("reasoning", thought), ("assistant", answer)],
        ),
    ];
    for token in [false, true] {
        let (addr, received) = upstream(cases.len());
        let mut args = vec![
            "--workers",
            "1",
            "--observe",
            "--upstream-provider",
            "gemini",
        ];
        if token {
            args.extend(["--cache-mode", "token"]);
        }
        let proxy = ProxyProcess::start(&format!("http://{addr}"), &args);
        for (path, body, _) in &cases {
            let response = ureq::post(proxy.url(path))
                .header("Content-Type", "application/json")
                .send(body.as_bytes())
                .unwrap();
            assert_eq!(response.status(), 200);
            assert_eq!(body_text(response), r#"{"echo":true}"#);
            assert_eq!(received.lock().unwrap().as_slice(), body.as_bytes());
        }
        let events = wait_for_events(&proxy, cases.len());
        assert_eq!(events.len(), cases.len());
        for (event, (path, _, expected)) in events.iter().zip(&cases) {
            assert_eq!(event.upstream_status, Some(200));
            assert_eq!(event.completion, CompletionState::Completed);
            assert_eq!(event.status.as_deref(), Some("observed"));
            let blocks = event
                .blocks
                .as_ref()
                .unwrap_or_else(|| panic!("missing blocks: {path}, token={token}"));
            assert_eq!(blocks.len(), expected.len());
            for &(kind, span) in expected {
                assert_eq!(blocks[kind].tokens, span.len().div_ceil(4) as u64);
                assert!(!blocks[kind].exact);
            }
        }
        assert!(!proxy.stderr_snapshot().contains("private-block-"));
    }
}

#[test]
fn provider_attempt_events_record_credential_kind_without_values() {
    type Case = (&'static str, &'static [(&'static str, &'static str)]);
    const CASES: &[Case] = &[
        ("none", &[]),
        ("bearer", &[("Authorization", "bEaReR sample-bearer-value")]),
        ("basic", &[("Authorization", "Basic dXNlcjpwYXNz")]),
        ("api_key", &[("X-Api-Key", "sample-x-api-key-value")]),
        ("api_key", &[("Api-Key", "sample-api-key-value")]),
        ("api_key", &[("X-Goog-Api-Key", "sample-google-key-value")]),
        (
            "other",
            &[("Authorization", "SamplePrivateScheme sample-opaque-value")],
        ),
        (
            "multiple",
            &[
                ("Authorization", "Bearer sample-multi-bearer"),
                ("X-Api-Key", "sample-multi-key"),
            ],
        ),
    ];
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{}", upstream.server_addr()),
        &[],
        &[("TOKENFOLD_PROXY_TOKEN", "sample-proxy-only-value")],
    );
    let provider = thread::spawn(move || {
        for (_, credentials) in CASES {
            let request = upstream
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            for &(name, expected) in *credentials {
                let header = request
                    .headers()
                    .iter()
                    .find(|header| header.field.as_str().as_str().eq_ignore_ascii_case(name));
                assert_eq!(header.map(|h| h.value.as_str()), Some(expected));
            }
            request.respond(Response::from_string("ok")).unwrap();
        }
    });
    for (_, credentials) in CASES {
        let mut request = ureq::get(proxy.url("/v1/models"))
            .header("X-TokenFold-Proxy-Token", "sample-proxy-only-value");
        for &(name, value) in *credentials {
            request = request.header(name, value);
        }
        assert_eq!(body_text(request.call().unwrap()), "ok");
    }
    provider.join().unwrap();
    let events = wait_for_events(&proxy, CASES.len());
    assert_eq!(events.len(), CASES.len());
    for (event, (expected, _)) in events.into_iter().zip(CASES) {
        assert_eq!(serde_json::to_value(event).unwrap()["auth_kind"], *expected);
    }
    let stderr = proxy.stderr_snapshot();
    for forbidden in ["sample-", "dXNlcjpwYXNz", "SamplePrivateScheme"] {
        assert!(
            !stderr.contains(forbidden),
            "credential text reached stderr"
        );
    }
}

#[test]
fn upstream_http_errors_preserve_status_body_and_retry_after() {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(&format!("http://{}", upstream.server_addr()), &[]);
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into();
    let statuses = [302, 400, 401, 429, 500, 529];
    let bodies: [(&str, &[u8], bool); 2] = [
        (
            "application/json",
            b"{\"error\": \"provider error\"}\n",
            true,
        ),
        (
            "text/event-stream",
            b"event: error\r\ndata: provider error\r\n\r\n",
            false,
        ),
    ];
    let handled = thread::spawn(move || {
        for status in statuses {
            for (content_type, body, buffered) in bodies {
                let request = upstream
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                    .unwrap();
                let mut headers = vec![
                    Header::from_bytes("Content-Type", content_type).unwrap(),
                    Header::from_bytes("Retry-After", "Wed, 09 Dec 2026 00:00:00 GMT").unwrap(),
                ];
                if status == 302 {
                    headers.push(Header::from_bytes("Location", "/landing").unwrap());
                }
                request
                    .respond(Response::new(
                        StatusCode(status),
                        headers,
                        body,
                        buffered.then_some(body.len()),
                        None,
                    ))
                    .unwrap();
            }
        }
    });
    for status in statuses {
        for (content_type, expected, _) in bodies {
            let mut response = client.get(proxy.url("/v1/models")).call().unwrap();
            assert_eq!(response.status(), status);
            assert_eq!(
                response.headers()["retry-after"],
                "Wed, 09 Dec 2026 00:00:00 GMT"
            );
            assert_eq!(response.headers()["content-type"], content_type);
            let mut bytes = Vec::new();
            response
                .body_mut()
                .as_reader()
                .read_to_end(&mut bytes)
                .unwrap();
            assert_eq!(bytes, expected);
        }
    }
    handled.join().unwrap();
    let events = wait_for_events(&proxy, statuses.len() * bodies.len());
    assert_eq!(events.len(), statuses.len() * bodies.len());
    for status in statuses {
        let matching = events.iter().filter(|event| {
            event.upstream_status == Some(status) && event.completion == CompletionState::Completed
        });
        assert_eq!(
            matching.count(),
            bodies.len(),
            "measurement status {status}"
        );
    }
}

#[test]
fn upstream_retry_replays_identical_bytes_after_the_rate_limit_and_records_two_attempts() {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let ledger = unique_temp_path("proxy_retry").with_extension("db");
    let attempt_log = ledger.with_extension("jsonl");
    let receipts = ledger.with_extension("receipts");
    std::fs::create_dir(&receipts).unwrap();
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{}", upstream.server_addr()),
        &[
            "--workers",
            "1",
            "--retry-max-attempts",
            "1",
            "--upstream-timeout-secs",
            "5",
            "--observations",
            "--observation-min-content-bytes",
            "0",
            "--receipts-dir",
            receipts.to_str().unwrap(),
        ],
        &[
            ("TOKENFOLD_ANALYTICS_ENABLED", "true"),
            ("TOKENFOLD_ANALYTICS_LEDGER_DB", ledger.to_str().unwrap()),
            ("TOKENFOLD_LOG", attempt_log.to_str().unwrap()),
        ],
    );
    let handled = thread::spawn(move || {
        let recv = || {
            upstream
                .recv_timeout(Duration::from_secs(4))
                .unwrap()
                .unwrap()
        };
        let mut first = recv();
        let mut bytes = Vec::new();
        first.as_reader().read_to_end(&mut bytes).unwrap();
        assert_eq!(first.url(), "/v1/chat/completions?fixture=retry");
        let first_at = Instant::now();
        first
            .respond(
                Response::from_string("rate-limited body")
                    .with_status_code(429)
                    .with_header(Header::from_bytes("Retry-After", "1").unwrap()),
            )
            .unwrap();
        let mut second = recv();
        assert!(
            first_at.elapsed() >= Duration::from_secs(1),
            "retried before Retry-After"
        );
        let mut replay = Vec::new();
        second.as_reader().read_to_end(&mut replay).unwrap();
        assert_eq!(second.url(), "/v1/chat/completions?fixture=retry");
        assert_eq!(replay, bytes);
        second
            .respond(
                Response::from_string(r#"{"usage":{"prompt_tokens":7}}"#)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
            )
            .unwrap();
    });
    let mut request = chat_with_one_tool_result();
    let tool: serde_json::Value =
        serde_json::from_str(request["messages"][2]["content"].as_str().unwrap()).unwrap();
    request["messages"][2]["content"] = serde_json::to_string_pretty(&tool).unwrap().into();
    let response = ureq::post(proxy.url("/v1/chat/completions?fixture=retry"))
        .header("Content-Type", "application/json")
        .send(request.to_string().as_bytes())
        .unwrap();
    assert_eq!(response.status(), 200);
    let receipt_id = response.headers()["x-tokenfold-receipt-id"]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(receipt_id.len() == 16 && receipt_id.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(body_text(response), r#"{"usage":{"prompt_tokens":7}}"#);
    handled.join().unwrap();
    let events = wait_for_events(&proxy, 2);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].request_id, events[1].request_id);
    assert_eq!(
        (events[0].attempt, events[0].upstream_status),
        (1, Some(429))
    );
    assert_eq!(
        (events[1].attempt, events[1].upstream_status),
        (2, Some(200))
    );
    assert_eq!(events[0].completion, CompletionState::Cancelled);
    assert!(events[0].provider_usage.is_none());
    assert_eq!(events[1].provider_usage.unwrap().prompt_tokens, Some(7));
    assert_eq!(std::fs::read_to_string(&ledger).unwrap().lines().count(), 1);
    let lines = wait_for_attempt_log(&attempt_log, 2);
    let attempts: Vec<_> = lines
        .lines()
        .map(|line| tokenfold_core::measurement::parse_event(line).unwrap())
        .collect();
    assert_eq!(
        attempts
            .iter()
            .map(|event| event.attempt)
            .collect::<Vec<_>>(),
        [1, 2]
    );
    assert!(attempts.iter().all(|event| event.request_id == receipt_id));
    let receipt = receipts.join(format!("{receipt_id}.receipt.json"));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !receipt.exists() {
        assert!(Instant::now() < deadline, "receipt publication timed out");
        thread::sleep(Duration::from_millis(25));
    }
    let persisted: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&receipt).unwrap()).unwrap();
    assert_eq!(persisted["request_id"], receipt_id);
    drop(proxy);
    std::fs::remove_file(ledger.with_extension("db.lock")).unwrap();
    std::fs::remove_file(ledger).unwrap();
    std::fs::remove_file(attempt_log.with_extension("jsonl.lock")).unwrap();
    std::fs::remove_file(attempt_log).unwrap();
    std::fs::remove_file(receipt).unwrap();
    std::fs::remove_file(receipts.join(".tokenfold-receipts.lock")).unwrap();
    std::fs::remove_dir(receipts).unwrap();
}

#[test]
fn upstream_retry_refuses_bad_hints_and_leaves_unrelated_statuses_unchanged() {
    for (status, hint, expected_sends) in [
        (529, "0", 2),
        (500, "0", 1),
        (429, "2", 1),
        (529, "not an HTTP date", 1),
    ] {
        let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let proxy = ProxyProcess::start(
            &format!("http://{}", upstream.server_addr()),
            &[
                "--workers",
                "1",
                "--retry-max-attempts",
                "1",
                "--upstream-timeout-secs",
                "2",
            ],
        );
        let handled = thread::spawn(move || {
            let first = upstream
                .recv_timeout(Duration::from_secs(3))
                .unwrap()
                .unwrap();
            first
                .respond(
                    Response::from_string("original refusal")
                        .with_status_code(status)
                        .with_header(Header::from_bytes("Retry-After", hint).unwrap()),
                )
                .unwrap();
            if expected_sends == 2 {
                let second = upstream
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap()
                    .unwrap();
                second.respond(Response::from_string("accepted")).unwrap();
            }
        });
        let client: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(4)))
            .build()
            .into();
        let head = expected_sends == 2;
        let response = if head {
            client.head(proxy.url("/v1/models")).call().unwrap()
        } else {
            client.get(proxy.url("/v1/models")).call().unwrap()
        };
        if expected_sends == 2 {
            assert_eq!(response.status(), 200);
            assert_eq!(body_text(response), "");
        } else {
            assert_eq!(response.status(), status);
            assert_eq!(response.headers()["retry-after"], hint);
            assert_eq!(body_text(response), "original refusal");
        }
        handled.join().unwrap();
        let events = wait_for_events(&proxy, expected_sends);
        assert_eq!(events.len(), expected_sends);
        if head {
            assert!(
                events
                    .iter()
                    .all(|e| e.completion == CompletionState::Completed)
            );
        }
    }
}

#[test]
fn upstream_retry_repeats_connect_failures_but_not_a_sent_request_without_headers() {
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(4)))
        .build()
        .into();
    let args = [
        "--workers",
        "1",
        "--retry-max-attempts",
        "1",
        "--connect-timeout-secs",
        "1",
        "--upstream-timeout-secs",
        "5",
    ];
    let refused = ProxyProcess::start(&format!("http://{}", free_addr()), &args);
    let result = client.get(refused.url("/v1/models")).call().unwrap();
    let events = wait_for_events(&refused, 2);
    assert_eq!(events.len(), 2, "{}", refused.stderr_snapshot());
    assert_eq!((events[0].attempt, events[1].attempt), (1, 2));
    assert_eq!(events[0].request_id, events[1].request_id);
    assert!(events.iter().all(|event| {
        event.upstream_status.is_none()
            && matches!(
                event.completion,
                CompletionState::Failed | CompletionState::TimedOut
            )
    }));
    assert_eq!(
        result.status(),
        if events[1].completion == CompletionState::TimedOut {
            504
        } else {
            502
        }
    );
    drop(refused);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(&format!("http://{}", listener.local_addr().unwrap()), &args);
    let upstream = thread::spawn(move || {
        // The peer received the request headers but dropped the connection before a response.
        drop(receive_fixture_request(&listener));
    });
    let result = client.post(proxy.url("/v1/models")).send("").unwrap();
    assert_eq!(result.status(), 502);
    upstream.join().unwrap();
    assert_eq!(wait_for_events(&proxy, 1).len(), 1);
}

#[test]
fn upstream_retry_uses_only_the_remaining_exchange_budget() {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(
        &format!("http://{}", upstream.server_addr()),
        &[
            "--workers",
            "1",
            "--retry-max-attempts",
            "1",
            "--upstream-timeout-secs",
            "2",
        ],
    );
    let handled = thread::spawn(move || {
        let first = upstream
            .recv_timeout(Duration::from_secs(4))
            .unwrap()
            .unwrap();
        first
            .respond(
                Response::from_string("rate limit")
                    .with_status_code(429)
                    .with_header(Header::from_bytes("Retry-After", "1").unwrap()),
            )
            .unwrap();
        let second = upstream
            .recv_timeout(Duration::from_secs(4))
            .unwrap()
            .unwrap();
        thread::sleep(Duration::from_millis(1500));
        let _ = second.respond(Response::from_string("too late"));
    });
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    let response = client.get(proxy.url("/v1/models")).call().unwrap();
    assert_eq!(
        response.status(),
        504,
        "the retry must not get a fresh two seconds"
    );
    let events = wait_for_events(&proxy, 2);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].upstream_status, Some(429));
    assert_eq!(events[1].attempt, 2);
    assert_eq!(events[1].upstream_status, None);
    assert_eq!(events[1].completion, CompletionState::TimedOut);
    handled.join().unwrap();
}

#[test]
fn upstream_retry_stops_sse_trickle_after_the_shared_deadline() {
    const EARLY: &[u8] = b"data: tick\n\n";
    const LATE: &[u8] = b"data: late_after_deadline\n\n";
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(
        &format!("http://{}", listener.local_addr().unwrap()),
        &[
            "--workers",
            "1",
            "--retry-max-attempts",
            "1",
            "--upstream-timeout-secs",
            "1",
        ],
    );
    let upstream = thread::spawn(move || {
        let mut first = receive_fixture_request(&listener);
        first.write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        // The zero-length 429 is framed without EOF. Closing too early can reset
        // the first connection on Windows before the proxy reads that response.
        let mut second = receive_fixture_request(&listener);
        drop(first);
        let ticks = 9;
        write!(second, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            ticks * EARLY.len() + LATE.len()
        ).unwrap();
        for _ in 0..ticks {
            if second.write_all(EARLY).is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(200));
        }
        let _ = second.write_all(LATE);
    });
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(4)))
        .build()
        .into();
    let response = client.get(proxy.url("/v1/models")).call().unwrap();
    assert_eq!(response.status(), 200, "{}", proxy.stderr_snapshot());
    let mut received = Vec::new();
    let _ = response
        .into_body()
        .into_reader()
        .read_to_end(&mut received);
    assert!(received.starts_with(EARLY));
    assert!(
        !received.ends_with(LATE),
        "trickling bytes exceeded the shared deadline"
    );
    let events = wait_for_events(&proxy, 2);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].upstream_status, Some(429));
    assert_eq!(events[1].upstream_status, Some(200));
    assert_eq!(events[1].attempt, 2);
    assert_eq!(events[1].completion, CompletionState::TimedOut);
    upstream.join().unwrap();
}

#[test]
fn claude_messages_accepts_twenty_mib_without_changing_the_wire_body() {
    const LENGTH: usize = 20 * 1024 * 1024;
    let mut bytes =
        br#"{"model":"claude-sonnet-4-6","max_tokens":32,"messages":[{"role":"user","content":""#
            .to_vec();
    let end = br#""}]}"#;
    bytes.resize(LENGTH - end.len(), b'x');
    bytes.extend_from_slice(end);
    let body = Arc::new(bytes);
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(
        &format!("http://{}", upstream.server_addr()),
        &["--stateless", "--workers", "1"],
    );
    let expected = Arc::clone(&body);
    let provider = thread::spawn(move || {
        let mut request = upstream
            .recv_timeout(Duration::from_secs(12))
            .unwrap()
            .unwrap();
        assert_eq!(request.url(), "/v1/messages");
        assert_eq!(request.body_length(), Some(LENGTH));
        let mut chunk = [0; 32 * 1024];
        for expected_chunk in expected.chunks(chunk.len()) {
            let received = &mut chunk[..expected_chunk.len()];
            request.as_reader().read_exact(received).unwrap();
            assert!(
                received == expected_chunk,
                "provider received changed request bytes"
            );
        }
        assert_eq!(request.as_reader().read(&mut chunk).unwrap(), 0);
        request
            .respond(Response::from_string(r#"{"accepted":true}"#))
            .unwrap();
    });
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(25)))
        .build()
        .into();
    let response = client
        .post(proxy.url("/v1/messages"))
        .header("Content-Type", "application/json")
        .send(body.as_slice())
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["x-tokenfold-skip-reason"], "oversized");
    assert_eq!(body_text(response), r#"{"accepted":true}"#);
    provider.join().unwrap();
}

#[test]
fn large_upstream_response_streams_before_the_body_is_complete() {
    const PREFIX_LEN: usize = 32 * 1024;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(&format!("http://{}", listener.local_addr().unwrap()), &[]);
    let (release, wait) = std::sync::mpsc::channel();
    let (close, wait_for_tail) = std::sync::mpsc::channel();
    let handled = thread::spawn(move || {
        let mut stream = receive_fixture_request(&listener);
        stream.write_all(b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 1048577\r\nRetry-After: 7\r\nConnection: close\r\n\r\n").unwrap();
        stream.write_all(&[b'a'; PREFIX_LEN]).unwrap();
        if wait.recv_timeout(Duration::from_secs(5)).is_ok() {
            stream.write_all(&[b'b'; PREFIX_LEN]).unwrap();
            let _ = wait_for_tail.recv_timeout(Duration::from_secs(5));
            stream.shutdown(std::net::Shutdown::Write).unwrap();
        }
    });
    let mut client = TcpStream::connect(&proxy.addr).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    client
        .write_all(b"GET /v1/models HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut reader = BufReader::new(client);
    let mut headers = String::new();
    loop {
        let mut line = String::new();
        assert!(
            reader
                .read_line(&mut line)
                .expect("response headers before the rest of the body is sent")
                > 0
        );
        if line == "\r\n" {
            break;
        }
        headers.push_str(&line);
    }
    assert!(headers.starts_with("HTTP/1.1 429"), "{headers}");
    assert!(headers.to_ascii_lowercase().contains("retry-after: 7\r\n"));
    // Prove data arrives before upstream releases the rest. The socket writer may retain a
    // partial buffer, so requiring all prefix bytes here can deadlock on split TCP reads.
    let mut first = [0];
    reader
        .read_exact(&mut first)
        .expect("body begins before upstream releases the rest");
    assert_eq!(first, [b'a']);
    release.send(()).unwrap();
    let mut prefix = [0; PREFIX_LEN - 1];
    reader.read_exact(&mut prefix).unwrap();
    assert_eq!(prefix, [b'a'; PREFIX_LEN - 1]);
    reader
        .read_exact(&mut first)
        .expect("second segment begins before upstream closes");
    assert_eq!(first, [b'b']);
    close.send(()).unwrap();
    handled.join().unwrap();
    let events = wait_for_events(&proxy, 1);
    assert_eq!(
        events.len(),
        1,
        "proxy stderr:\n{}",
        proxy.stderr_snapshot()
    );
    assert_eq!(events[0].upstream_status, Some(429));
    assert_ne!(events[0].completion, CompletionState::Completed);
}

#[test]
fn bodyless_provider_responses_report_completed_attempts() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(&format!("http://{}", listener.local_addr().unwrap()), &[]);
    let (acknowledge, received) = std::sync::mpsc::channel();
    let handled = thread::spawn(move || {
        for response in [
            b"HTTP/1.1 200 OK\r\nContent-Length: 128\r\nConnection: close\r\n\r\n".as_slice(),
            b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n",
            b"HTTP/1.1 304 Not Modified\r\nContent-Length: 96\r\nConnection: close\r\n\r\n",
        ] {
            let mut stream = receive_fixture_request(&listener);
            stream.write_all(response).unwrap();
            // Test response framing, not whether closing the fixture immediately delivers writes.
            if received.recv_timeout(Duration::from_secs(5)).is_err() {
                return;
            }
        }
    });
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    let url = proxy.url("/v1/models");
    let head = client.head(&url).call().unwrap();
    assert_eq!(
        head.status(),
        200,
        "proxy stderr:\n{}",
        proxy.stderr_snapshot()
    );
    assert_eq!(head.headers()["content-length"], "128");
    assert!(body_text(head).is_empty());
    acknowledge.send(()).unwrap();
    let no_content = client.get(&url).call().unwrap();
    assert_eq!(
        no_content.status(),
        204,
        "proxy stderr:\n{}",
        proxy.stderr_snapshot()
    );
    assert!(body_text(no_content).is_empty());
    acknowledge.send(()).unwrap();
    let not_modified = client.get(&url).call().unwrap();
    assert_eq!(
        not_modified.status(),
        304,
        "proxy stderr:\n{}",
        proxy.stderr_snapshot()
    );
    assert_eq!(not_modified.headers()["content-length"], "96");
    assert!(body_text(not_modified).is_empty());
    acknowledge.send(()).unwrap();
    handled.join().unwrap();

    let events = wait_for_events(&proxy, 3);
    assert_eq!(
        events.len(),
        3,
        "proxy stderr:\n{}",
        proxy.stderr_snapshot()
    );
    for status in [200, 204, 304] {
        let event = events
            .iter()
            .find(|event| event.upstream_status == Some(status))
            .expect("each response produces an event with the upstream status");
        assert_eq!(
            event.completion,
            CompletionState::Completed,
            "HTTP {status}"
        );
        assert_eq!(event.usage_disposition, UsageDisposition::Absent);
    }
}

#[test]
fn a_buffered_body_timeout_returns_504_and_records_the_upstream_status() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(
        &format!("http://{}", listener.local_addr().unwrap()),
        &["--upstream-timeout-secs", "1"],
    );
    let (release, wait) = std::sync::mpsc::channel();
    let handled = thread::spawn(move || {
        let mut stream = receive_fixture_request(&listener);
        stream.write_all(b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 9\r\nConnection: close\r\n\r\npartial").unwrap();
        let _ = wait.recv_timeout(Duration::from_secs(4));
    });
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    let response = client.get(proxy.url("/v1/models")).call().unwrap();
    assert_eq!(response.status(), 504);
    let events = wait_for_events(&proxy, 1);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].upstream_status, Some(429));
    assert_eq!(events[0].completion, CompletionState::TimedOut);
    release.send(()).unwrap();
    handled.join().unwrap();
}

#[test]
fn independent_upstream_phase_timeouts_preserve_response_and_measurement_boundaries() {
    for (scheme, flag, phase, client_status, upstream_status) in [
        ("https", "--connect-timeout-secs", "tls", 504, None),
        ("http", "--response-timeout-secs", "headers", 504, None),
        ("http", "--stream-timeout-secs", "buffered", 504, Some(429)),
        ("http", "--stream-timeout-secs", "sse", 200, Some(200)),
        ("http", "--response-timeout-secs", "global", 504, None),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (global, phase_limit) = if phase == "global" {
            ("1", "5")
        } else {
            ("10", "1")
        };
        let proxy = ProxyProcess::start(
            &format!("{scheme}://{}", listener.local_addr().unwrap()),
            &[
                "--workers",
                "1",
                "--upstream-timeout-secs",
                global,
                flag,
                phase_limit,
            ],
        );
        let (release, wait) = std::sync::mpsc::channel();
        let upstream = thread::spawn(move || {
            let mut stream = if phase == "tls" {
                listener.accept().unwrap().0
            } else {
                receive_fixture_request(&listener)
            };
            if phase == "buffered" {
                stream.write_all(b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 20\r\nConnection: close\r\n\r\npartial").unwrap();
            } else if phase == "sse" {
                stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 200\r\nConnection: close\r\n\r\ndata: { \"tick\": 1 }\n\n").unwrap();
            }
            let _ = wait.recv_timeout(Duration::from_secs(4));
        });
        let client: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(6)))
            .build()
            .into();
        let response = client.get(proxy.url("/v1/models")).call().unwrap();
        assert_eq!(response.status(), client_status, "{phase}");
        if phase == "sse" {
            let mut received = String::new();
            // Once SSE headers and bytes are forwarded the downstream status cannot become 504.
            let _ = response
                .into_body()
                .into_reader()
                .read_to_string(&mut received);
            assert!(received.contains("data: { \"tick\": 1 }"), "{received:?}");
        }
        let events = wait_for_events(&proxy, 1);
        assert_eq!(events.len(), 1, "{phase}");
        assert_eq!(events[0].attempt, 1, "{phase}");
        assert_eq!(events[0].upstream_status, upstream_status, "{phase}");
        assert_eq!(events[0].completion, CompletionState::TimedOut, "{phase}");
        release.send(()).unwrap();
        upstream.join().unwrap();
    }
}

fn receive_fixture_request(listener: &TcpListener) -> TcpStream {
    let (mut stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(&mut stream);
    let mut line = String::new();
    loop {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
    }
    stream
}

#[test]
fn upstream_redirect_is_returned_without_following_it() {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(&format!("http://{}", upstream.server_addr()), &[]);
    let handled = thread::spawn(move || {
        let request = upstream
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        request
            .respond(
                Response::from_string("redirect body")
                    .with_status_code(302)
                    .with_header(Header::from_bytes("Location", "/landing").unwrap()),
            )
            .unwrap();
        if let Some(next) = upstream.recv_timeout(Duration::from_secs(1)).unwrap() {
            next.respond(Response::from_string("redirect followed"))
                .unwrap();
            return true;
        }
        false
    });
    let client: ureq::Agent = ureq::Agent::config_builder()
        .max_redirects(0)
        .build()
        .into();
    let response = client.get(proxy.url("/v1/models")).call().unwrap();
    assert_eq!(response.status(), 302);
    assert_eq!(response.headers()["location"], "/landing");
    assert_eq!(body_text(response), "redirect body");
    assert!(!handled.join().unwrap());
}

/// Serves one request with a complete JSON body (explicit Content-Length, so the proxy buffers it
/// instead of streaming it).
fn spawn_json_upstream(body: &'static str, content_type: &'static str) -> String {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let addr = server.server_addr().to_string();
    thread::spawn(move || {
        if let Ok(request) = server.recv() {
            let headers = vec![Header::from_bytes("Content-Type", content_type).unwrap()];
            let _ = request.respond(Response::new(
                StatusCode(200),
                headers,
                std::io::Cursor::new(body.as_bytes().to_vec()),
                Some(body.len()),
                None,
            ));
        }
    });
    addr
}

fn chat_request(model: &str, stream: bool) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "model": model,
        "messages": [{"role": "user", "content": "hello there"}],
        "stream": stream
    }))
    .unwrap()
}

#[test]
fn anthropic_context_limits_follow_the_upstream_credential_model_and_beta() {
    const ERROR: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 145 tokens > 100 maximum"}}"#;
    const BETA_ERROR: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 1200 tokens > 1000 maximum"}}"#;
    const OK: &str = r#"{"type":"message","usage":{"input_tokens":33,"output_tokens":3}}"#;
    const BETA: &str = "context-1m-2025-08-07";
    let cases = [
        (
            "limit-fixture",
            "fixture-key-1",
            false,
            800,
            ERROR,
            false,
            None,
        ),
        ("limit-fixture", "fixture-key-1", true, 800, OK, false, None),
        (
            "limit-fixture",
            "fixture-key-2",
            false,
            800,
            OK,
            false,
            None,
        ),
        (
            "other-limit-fixture",
            "fixture-key-1",
            false,
            800,
            OK,
            false,
            None,
        ),
        ("limit-fixture", "fixture-key-1", false, 5, OK, false, None),
        (
            "limit-fixture",
            "fixture-key-1",
            false,
            800,
            OK,
            false,
            Some(100),
        ),
        (
            "limit-fixture",
            "fixture-key-1",
            true,
            4400,
            BETA_ERROR,
            true,
            None,
        ),
        ("limit-fixture", "fixture-key-1", true, 800, OK, false, None),
        (
            "limit-fixture",
            "fixture-key-1",
            true,
            4400,
            OK,
            false,
            Some(1000),
        ),
        (
            "limit-fixture",
            "fixture-key-1",
            false,
            800,
            OK,
            false,
            Some(100),
        ),
    ];
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(
        &format!("http://{}", upstream.server_addr()),
        &["--no-compress", "--max-compress-bytes", "512"],
    );
    let provider = thread::spawn(move || {
        for (_, key, beta, _, body, chunked, _) in cases {
            let mut request = upstream
                .recv_timeout(Duration::from_secs(6))
                .unwrap()
                .unwrap();
            let value = |name| {
                request
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv(name))
                    .map(|h| h.value.as_str())
            };
            assert_eq!(value("X-Api-Key"), Some(key));
            assert_eq!(value("Anthropic-Beta"), beta.then_some(BETA));
            std::io::copy(request.as_reader(), &mut std::io::sink()).unwrap();
            let status = if body == OK { 200 } else { 400 };
            request
                .respond(Response::new(
                    StatusCode(status),
                    vec![Header::from_bytes("Content-Type", "application/json").unwrap()],
                    std::io::Cursor::new(body.as_bytes()),
                    (!chunked).then_some(body.len()),
                    None,
                ))
                .unwrap();
        }
    });
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    for (model, key, beta, size, raw, _, expected_limit) in cases {
        let request = serde_json::json!({
            "model": model, "max_tokens": 50000,
            "messages": [{"role":"user","content":"x".repeat(size)}]
        })
        .to_string();
        let mut outgoing = client
            .post(proxy.url("/v1/messages"))
            .header("Content-Type", "application/json")
            .header("X-Api-Key", key);
        if beta {
            outgoing = outgoing.header("Anthropic-Beta", BETA);
        }
        let response = outgoing.send(request.as_bytes()).unwrap();
        assert_eq!(response.status(), if raw == OK { 200 } else { 400 });
        let warning = response
            .headers()
            .get("x-tokenfold-context-warning")
            .map(|header| header.to_str().unwrap().to_owned());
        assert_eq!(body_text(response), raw);
        if let Some(limit) = expected_limit {
            let warning = warning.expect("near a learned limit");
            assert!(warning.starts_with("estimated-input="), "{warning}");
            assert!(
                warning.ends_with(&format!("; limit={limit}; source=provider")),
                "{warning}"
            );
        } else {
            assert!(warning.is_none(), "{warning:?}");
        }
    }
    provider.join().unwrap();
}

#[test]
fn anthropic_context_limit_uses_the_registry_above_the_default_compression_cap() {
    let request = serde_json::json!({
        "model": "claude-sonnet-4-6", "max_tokens": 128000,
        "messages": [{"role":"user","content":"x".repeat(3_600_000)}]
    })
    .to_string();
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(&format!("http://{}", upstream.server_addr()), &[]);
    let size = request.len() as u64;
    let provider = thread::spawn(move || {
        let mut upstream = upstream
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap();
        assert_eq!(
            std::io::copy(upstream.as_reader(), &mut std::io::sink()).unwrap(),
            size
        );
        upstream
            .respond(
                Response::from_string(
                    r#"{"type":"message","usage":{"input_tokens":900050,"output_tokens":3}}"#,
                )
                .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
            )
            .unwrap();
    });
    let response = ureq::post(proxy.url("/v1/messages"))
        .header("Content-Type", "application/json")
        .header("Anthropic-Beta", "context-1m-2025-08-07")
        .send(request.as_bytes())
        .unwrap();
    assert_eq!(
        response.status(),
        200,
        "the proxy must not reject an estimate"
    );
    assert!(
        response.headers()["x-tokenfold-context-warning"]
            .to_str()
            .unwrap()
            .ends_with("; limit=1000000; source=registry")
    );
    assert_eq!(response.headers()["x-tokenfold-skip-reason"], "oversized");
    assert!(body_text(response).contains(r#""input_tokens":900050"#));
    provider.join().unwrap();
}

#[test]
fn anthropic_client_usage_projects_only_opt_in_input_without_changing_measurements() {
    const MESSAGE: &str = r#"{ "type":"message","content":[{"type":"thinking","signature":"sig\/\u0062"}],"usage":{ "input_tokens":12,"output_tokens":3,"cache_creation_input_tokens":5,"cache_read_input_tokens":32 } }"#;
    const START: &str = concat!(
        "event: ping\r\ndata: {\"type\":\"ping\"}\r\n\r\n",
        "event: message_start\r\ndata: ",
        r#"{ "type":"message_start","message":{"type":"message","usage":{ "input_tokens":12,"output_tokens":3,"cache_creation_input_tokens":5,"cache_read_input_tokens":32 } } }"#,
        "\r\n\r\n",
        "event: message_delta\r\ndata: {\"type\":\"message_delta\",\"usage\":{\"input_tokens\":12,\"output_tokens\":4}}\r\n\r\n",
        "event: message_delta\r\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":5}}\r\n\r\n",
        "event: message_stop\r\ndata: {\"type\":\"message_stop\"}\r\n\r\n"
    );
    let rows = vec![serde_json::json!({"name": "fixture", "status": "complete", "value": 17}); 100];
    let text = serde_json::to_string_pretty(&rows).unwrap();
    for (stream, options, adjust) in [
        (false, &[][..], false),
        (false, &["--client-usage", "uncompressed"], true),
        (
            false,
            &["--client-usage", "uncompressed", "--observe"],
            false,
        ),
        (true, &["--client-usage", "uncompressed"], true),
        (
            false,
            &["--client-usage", "uncompressed", "--claude-service"],
            true,
        ),
    ] {
        let wire = serde_json::json!({
            "model": "claude-sonnet-4-6", "max_tokens": 32, "stream": stream,
            "messages": [
                {"role": "user", "content": "Read the local fixture."},
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "toolu_fixture", "name": "read", "input": {}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_fixture", "content": [
                        {"type": "text", "text": text}
                    ]}
                ]}
            ]
        })
        .to_string();
        let raw = if stream { START } else { MESSAGE };
        let upstream = if stream {
            spawn_sse_upstream(vec![START])
        } else {
            spawn_json_upstream(MESSAGE, "application/json")
        };
        let ledger = unique_temp_path("anthropic_client_usage").with_extension("db");
        let proxy = ProxyProcess::start_with_env(
            &format!("http://{upstream}"),
            options,
            &[
                ("TOKENFOLD_POLICY_DEADLINE_MS", "1000"),
                (
                    "TOKENFOLD_ANALYTICS_ENABLED",
                    if adjust { "true" } else { "false" },
                ),
                ("TOKENFOLD_ANALYTICS_LEDGER_DB", ledger.to_str().unwrap()),
            ],
        );
        let response = ureq::post(proxy.url("/v1/messages"))
            .header("Content-Type", "application/json")
            .send(wire.as_bytes())
            .unwrap();
        let projected = response.headers().get("x-tokenfold-client-usage").cloned();
        let received = body_text(response);
        let events = wait_for_events(&proxy, 1);
        let event = &events[0];
        assert_eq!(event.usage_disposition, UsageDisposition::Reported);
        let provider = event.provider_usage.unwrap();
        assert_eq!(provider.prompt_tokens, Some(12));
        assert_eq!(provider.cache_read_tokens, Some(32));
        assert_eq!(provider.cache_write_tokens, Some(5));
        assert_eq!(provider.completion_tokens, Some(if stream { 5 } else { 3 }));
        let saved = event.local_before_tokens.unwrap() - event.local_after_tokens.unwrap();
        if adjust {
            assert!(saved > 0, "fixture must compress");
            assert_eq!(projected.unwrap(), "uncompressed-estimate");
            assert_eq!(
                received,
                raw.replace(
                    r#""input_tokens":12"#,
                    &format!(r#""input_tokens":{}"#, 12 + saved)
                )
            );
            // The terminal event is logged after its single ledger row is appended.
            let persisted = std::fs::read(&ledger).unwrap();
            drop(proxy);
            std::fs::remove_file(ledger.with_extension("db.lock")).unwrap();
            std::fs::remove_file(&ledger).unwrap();
            let record: tokenfold_core::stats::LedgerRecord =
                serde_json::from_slice(&persisted).unwrap();
            assert_eq!(record.route.as_deref(), Some("/v1/messages"));
            assert_eq!(record.provider_usage, Some(provider));
            assert_eq!(
                record.client.as_deref(),
                options.contains(&"--claude-service").then_some("claude")
            );
        } else {
            assert!(projected.is_none());
            assert_eq!(received, raw);
        }
    }
}

#[test]
fn proxy_omits_accept_encoding_and_measures_nested_stream_usage() {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(&format!("http://{}", upstream.server_addr()), &[]);
    let stream = "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":11,\"cache_read_input_tokens\":9,\"cache_creation_input_tokens\":3}}}\n\n";
    let handled = thread::spawn(move || {
        let request = upstream
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        let encoding = request
            .headers()
            .iter()
            .find(|header| header.field.equiv("Accept-Encoding"))
            .map(|header| header.value.as_str().to_owned());
        request
            .respond(
                Response::from_string(stream)
                    .with_header(Header::from_bytes("Content-Type", "text/event-stream").unwrap()),
            )
            .unwrap();
        encoding
    });
    let response = ureq::get(proxy.url("/v1/messages"))
        .header("Accept-Encoding", "gzip, br")
        .call()
        .unwrap();
    assert_eq!(body_text(response), stream);
    assert_eq!(handled.join().unwrap(), None);
    let events = wait_for_events(&proxy, 1);
    assert_eq!(events.len(), 1);
    let usage = serde_json::to_value(events[0].provider_usage.unwrap()).unwrap();
    assert_eq!(usage["cache_read_tokens"], 9);
    assert_eq!(usage["cache_write_tokens"], 3);
}

#[test]
fn proxy_attribution_stays_local_and_hashes_only_the_effective_labels() {
    let ledger = unique_temp_path("proxy_attribution").with_extension("db");
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{}", upstream.server_addr()),
        &[
            "--no-env-proxy",
            "--workers",
            "1",
            "--attribution",
            "agent=private-worker,project=private-default,tag=private-team",
            "--upstream-provider",
            "ollama",
        ],
        &[
            ("TOKENFOLD_ANALYTICS_ENABLED", "true"),
            ("TOKENFOLD_ANALYTICS_LEDGER_DB", ledger.to_str().unwrap()),
        ],
    );
    const PATH: &str = "/v1/messages?beta=a%2Fb&k=a&k=b";
    const BODY: &str = r#"{"model":"claude-test","messages":[{"role":"user","content":"hello"}]}"#;
    let cases = [
        ("", None, "private-default"),
        ("", Some("private-header"), "private-header"),
        ("/p/private-path", None, "private-path"),
        (
            "/p/private-match.1_2",
            Some("private-match.1_2"),
            "private-match.1_2",
        ),
    ];
    let count = cases.len();
    let handler = thread::spawn(move || {
        for _ in 0..count {
            let mut request = upstream
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!(request.url(), PATH);
            assert!(
                !request
                    .headers()
                    .iter()
                    .any(|h| h.field.equiv("X-TokenFold-Project"))
            );
            let mut body = String::new();
            request.as_reader().read_to_string(&mut body).unwrap();
            assert_eq!(body, BODY);
            request.respond(Response::from_string("ok")).unwrap();
        }
    });
    for (prefix, header, _) in cases {
        let mut request = ureq::post(proxy.url(&format!("{prefix}{PATH}")))
            .header("Content-Type", "application/json");
        if let Some(label) = header {
            request = request.header("X-TokenFold-Project", label);
        }
        assert_eq!(body_text(request.send(BODY.as_bytes()).unwrap()), "ok");
    }
    handler.join().unwrap();
    let events = wait_for_events(&proxy, count);
    let rows = tokenfold_core::stats::LedgerStore::new(&ledger)
        .read_all()
        .unwrap();
    assert_eq!(events.len(), count);
    assert_eq!(rows.len(), count);
    let agent = opaque_id("private-worker");
    for ((event, row), (_, _, label)) in events.iter().zip(&rows).zip(cases) {
        let project = opaque_id(label);
        assert_eq!(event.agent_label.as_deref(), Some(agent.as_str()));
        assert_eq!(event.project_hash.as_deref(), Some(project.as_str()));
        assert_eq!(row.agent_label, event.agent_label);
        assert_eq!(row.project_hash, event.project_hash);
        assert_eq!(row.provider_label.as_deref(), Some("ollama"));
        assert_eq!(row.tag, Some(opaque_id("private-team")));
        assert_eq!(row.route.as_deref(), Some("/v1/messages"));
    }
    assert!(!proxy.stderr_snapshot().contains("private-"));
    assert!(
        !std::fs::read_to_string(&ledger)
            .unwrap()
            .contains("private-")
    );
    drop(proxy);
    std::fs::remove_file(ledger.with_extension("db.lock")).ok();
    std::fs::remove_file(ledger).unwrap();
}

#[test]
fn invalid_or_ambiguous_attribution_never_reaches_an_upstream_or_control_route() {
    let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(
        &format!("http://{}", upstream.local_addr().unwrap()),
        &["--no-env-proxy"],
    );
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(3)))
        .build()
        .into();
    let oversized = "a".repeat(129);
    for (path, labels) in [
        ("/v1/models", &["private-dup", "private-dup"][..]),
        ("/v1/models", &["private-invalid/value"]),
        ("/v1/models", &[oversized.as_str()]),
        ("/p/private-path/v1/models", &["private-other"]),
        ("/p/_private-bad/v1/models", &[]),
        ("/p/private-path/p/private-other/v1/models", &[]),
        ("/p/private-path//v1/models", &[]),
        ("/p/private-path/stats", &[]),
        ("/p/private-path/dashboard", &[]),
    ] {
        let mut request = client.get(proxy.url(path));
        for label in labels {
            request = request.header("X-TokenFold-Project", *label);
        }
        let response = request.call().unwrap();
        assert_eq!(response.status(), 400, "{path}");
        assert!(!body_text(response).contains("private-"));
    }
    upstream.set_nonblocking(true).unwrap();
    assert_eq!(
        upstream.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(!proxy.stderr_snapshot().contains("private-"));
}

#[test]
fn proxy_writes_one_private_ledger_row_per_forward_and_sums_cache_usage() {
    let ledger = unique_temp_path("proxy_writes").with_extension("db");
    let lock = std::fs::OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(ledger.with_extension("db.lock"))
        .unwrap();
    lock.lock().unwrap();
    let mut held_lock = Some(lock);
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{}", upstream.server_addr()),
        &[],
        &[
            ("TOKENFOLD_ANALYTICS_ENABLED", "true"),
            ("TOKENFOLD_ANALYTICS_LEDGER_DB", ledger.to_str().unwrap()),
        ],
    );
    let handled = thread::spawn(move || {
        for status in [200, 429, 200, 200] {
            let request = upstream
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            request.respond(Response::from_string(r#"{"usage":{"input_tokens":11,"output_tokens":3,"cache_read_input_tokens":7,"cache_creation_input_tokens":2,"cache_creation":{"ephemeral_1h_input_tokens":1}}}"#)
                .with_status_code(status).with_header(Header::from_bytes("Content-Type", "application/json").unwrap())).unwrap();
        }
    });
    let client: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(3)))
        .build()
        .into();
    for (path, model, status) in [
        ("/v1/messages?tag=excluded-query", "claude-test", 200),
        ("/v1/messages", "ghp_synthetic_test_only_credential", 429),
        ("/excluded-request-path", "claude-test", 200),
        ("/v1/messages", "excluded-private-tenant-model", 200),
    ] {
        let request = serde_json::json!({"model":model,"messages":[{"role":"user","content":"excluded prompt"}]});
        let response = client
            .post(proxy.url(path))
            .header("Content-Type", "application/json")
            .header("X-TokenFold-Request-Id", "excluded-request-id")
            .header("X-TokenFold-Session-Id", "excluded-session-id")
            .send(request.to_string().as_bytes())
            .unwrap();
        assert_eq!(response.status(), status);
        let _ = body_text(response);
        drop(held_lock.take());
    }
    handled.join().unwrap();
    assert_eq!(wait_for_events(&proxy, 4).len(), 4);
    let summary = body_text(client.get(proxy.url("/stats")).call().unwrap());
    let stats: serde_json::Value = serde_json::from_str(&summary).unwrap();
    assert_eq!(stats["requests"], 4);
    assert_eq!(stats["cache"]["cache_read_tokens"], 28);
    assert_eq!(stats["cache"]["cache_write_tokens"], 8);
    assert_eq!(stats["cache"]["cache_write_1h_tokens"], 4);
    let rows = stats["recent_requests"].as_array().unwrap();
    let session = tokenfold_core::measurement::opaque_id("excluded-session-id");
    assert!(rows.iter().all(|row| row["session_id"] == session));
    for row in rows {
        let total = row["total_ms"].as_f64().unwrap();
        assert!(total >= row["upstream_ttfb_ms"].as_f64().unwrap());
    }
    assert!(rows.iter().any(|row| row["transform_ms"].is_number()));
    assert!(rows.iter().any(|row| row.get("transform_ms").is_none()));
    let mut totals: Vec<_> = rows
        .iter()
        .map(|row| row["total_ms"].as_f64().unwrap())
        .collect();
    totals.sort_unstable_by(f64::total_cmp);
    assert_eq!(stats["latency"]["p50_ms"], totals[1]);
    assert_eq!(stats["latency"]["p95_ms"], totals[3]);
    assert!(
        rows.iter()
            .all(|row| row["surface"] == "proxy" && row["original_tokens"].as_u64().unwrap() > 0)
    );
    assert_eq!(
        rows.iter()
            .filter(|row| row["route"] == "/v1/messages")
            .count(),
        3
    );
    assert_eq!(
        rows.iter().filter(|row| row["model"] == "claude").count(),
        2
    );
    assert_eq!(
        rows.iter()
            .filter(|row| row["model"]
                .as_str()
                .is_some_and(|model| model.starts_with("model-")))
            .count(),
        1
    );
    let persisted = std::fs::read_to_string(&ledger).unwrap();
    assert_eq!(persisted.lines().count(), 4);
    for private in ["excluded", "ghp_synthetic_test_only_credential"] {
        assert!(!persisted.contains(private));
    }
    std::fs::remove_file(ledger.with_extension("db.lock")).unwrap();
    std::fs::remove_file(ledger).unwrap();
}

#[test]
fn proxy_does_not_scan_a_content_encoded_response_for_usage() {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(&format!("http://{}", upstream.server_addr()), &[]);
    // Even bytes that resemble JSON must not be interpreted under an unknown coding.
    let body = r#"{"usage":{"total_tokens":37}}"#;
    let handled = thread::spawn(move || {
        let request = upstream
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        request
            .respond(
                Response::from_string(body)
                    .with_header(Header::from_bytes("Content-Encoding", "test-coding").unwrap()),
            )
            .unwrap();
    });
    let response = ureq::get(proxy.url("/v1/models")).call().unwrap();
    assert_eq!(response.headers()["content-encoding"], "test-coding");
    assert_eq!(body_text(response), body);
    handled.join().unwrap();
    let events = wait_for_events(&proxy, 1);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].completion, CompletionState::Completed);
    assert_eq!(events[0].usage_disposition, UsageDisposition::Absent);
    assert_eq!(events[0].provider_usage, None);
}

#[test]
fn streamed_sse_usage_emits_exactly_one_measurement_event() {
    let upstream_addr = spawn_sse_upstream(vec![
        "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
        "data: {\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5,\"total_tokens\":15}}\n\n",
        "data: {\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5,\"total_tokens\":15}}\n\n",
        "data: [DONE]\n\n",
    ]);
    let proxy = ProxyProcess::start(&format!("http://{upstream_addr}"), LEGACY_ENVELOPE);
    let expected = host_feature_digest(&proxy);
    let response = ureq::post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Session-Id", "sess-abc")
        .send(&chat_request("gpt-4o-mini", true))
        .unwrap();
    assert_eq!(
        response.headers()["x-tokenfold-feature-digest"]
            .to_str()
            .unwrap(),
        expected
    );
    let text = body_text(response);
    assert!(
        text.contains("data: [DONE]"),
        "stream must be forwarded verbatim"
    );

    let events = wait_for_events(&proxy, 1);
    assert_eq!(
        events.len(),
        1,
        "one terminal event per attempt, got {events:?}"
    );
    let event = &events[0];
    assert_eq!(event.feature_digest.as_deref(), Some(expected.as_str()));
    assert_eq!(event.completion, CompletionState::Completed);
    assert_eq!(event.usage_disposition, UsageDisposition::Reported);
    // The repeated cumulative snapshot is merged, never summed.
    assert_eq!(event.provider_usage.unwrap().total(), Some(15));
    assert_eq!(event.attempt, 1);
    assert_eq!(
        event.model,
        Some(ModelResolution::Known {
            model: "gpt-4o-mini".to_string(),
            tokenizer: "o200k_base".to_string()
        })
    );
    // Local counts come from the compression report, and the delta is the provider's prompt count
    // minus the local input-side count (never its completion tokens).
    let local_after = event
        .local_after_tokens
        .expect("compression report carries local counts");
    assert_eq!(event.provider_delta_tokens, Some(10 - local_after as i64));
    assert!(event.estimator.is_some());
    assert!(
        event
            .policy_revision
            .as_deref()
            .is_none_or(|revision| revision.contains('@')),
        "a policy revision is an id@version list: {:?}",
        event.policy_revision
    );
    // The session id is recorded, but never in its raw form.
    assert_eq!(
        event.session_id.as_deref(),
        Some(opaque_id("sess-abc").as_str())
    );
    assert!(!proxy.stderr_snapshot().contains("sess-abc"));
}

#[test]
fn proxy_does_not_log_secret_shaped_request_metadata_or_upstream_paths() {
    let (upstream_addr, received) = spawn_echo_upstream();
    let base = "sk-proj-synthetic_log_base_not_a_key";
    let path = "ghp_synthetic_log_path_not_a_key";
    let query = "ghp_synthetic_log_query_not_a_key";
    let model = "github_pat_synthetic_log_model_not_a_key";
    let id = "sk-ant-api03-synthetic_log_id_not_a_key";
    let payload = chat_request(model, false);
    let proxy = ProxyProcess::start(
        &format!("http://{upstream_addr}/{base}"),
        &["--no-compress"],
    );

    let response = ureq::post(proxy.url(&format!("/private/{path}?query={query}")))
        .header("Content-Type", "application/json")
        .header("X-TokenFold-Request-Id", id)
        .send(&payload)
        .unwrap();
    assert_eq!(body_text(response), r#"{"echo":true}"#);
    assert_eq!(*received.lock().unwrap(), payload);

    let events = wait_for_events(&proxy, 1);
    assert_eq!(events.len(), 1);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let stderr = loop {
        let stderr = proxy.stderr_snapshot();
        if stderr
            .lines()
            .any(|line| line.starts_with("POST ") && line.contains(" -> 200 ("))
        {
            break stderr;
        }
        assert!(std::time::Instant::now() < deadline, "missing access log");
        thread::sleep(Duration::from_millis(20));
    };
    let leaks: Vec<_> = [base, path, query, model, id]
        .into_iter()
        .map(|sample| stderr.contains(sample))
        .collect();
    assert_eq!(
        leaks, [false; 5],
        "leaks: base, path, query, model, request ID"
    );
    assert!(stderr.contains("POST passthrough -> 200 ("));
    assert_eq!(events[0].model, None);
    assert_eq!(events[0].request_id, format!("tc-{}", opaque_id(id)));
}

#[test]
fn non_streaming_json_usage_is_measured_with_local_counts_and_a_signed_delta() {
    let upstream_addr = spawn_json_upstream(
        "{\"id\":\"cmpl-1\",\"choices\":[{\"message\":{\"content\":\"hi\"}}],\
         \"usage\":{\"prompt_tokens\":12,\"completion_tokens\":3,\"total_tokens\":15}}",
        "application/json",
    );
    let proxy = ProxyProcess::start(&format!("http://{upstream_addr}"), LEGACY_ENVELOPE);
    let response = ureq::post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .send(&chat_request("gpt-4.1", false))
        .unwrap();
    assert!(body_text(response).contains("cmpl-1"));

    let events = wait_for_events(&proxy, 1);
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(event.usage_disposition, UsageDisposition::Reported);
    assert_eq!(event.provider_usage.unwrap().prompt_tokens, Some(12));
    assert!(event.estimator.as_ref().unwrap().is_exact);
    let local_after = event.local_after_tokens.unwrap();
    assert_eq!(event.provider_delta_tokens, Some(12 - local_after as i64));
    assert!(event.local_transform_micros.is_some());
}

#[test]
fn anthropic_thinking_is_preserved_without_exempting_a_credential_match() {
    const ORDINARY: &str = "sk-TESTONLY1234509876abcdefghijkl";
    const PROTECTED: &str = "sk-FIXTURE1234509876abcdefghijklmnopqrstuvwxyz";
    const THINKING: &str = r#"{ "type":"thinking", "thinking":"example sk-hint keep\/\u0061", "signature":"sig\/\u0062" }"#;
    let request = |signed: &str| {
        format!(
            r#"{{ "model":"claude-sonnet-4-6", "max_tokens":32, "messages":[
            {{"role":"user","content":"{ORDINARY}"}},
            {{"role":"assistant","content":[{signed},{{"type":"text","text":"fixture"}}]}},
            {{"role":"user","content":"continue"}}
        ] }}"#
        )
    };
    for flags in [&[][..], LEGACY_ENVELOPE] {
        let (upstream, received) = spawn_echo_upstream_for(4);
        let proxy = ProxyProcess::start_with_env(
            &format!("http://{upstream}"),
            flags,
            &[("TOKENFOLD_POLICY_DEADLINE_MS", "0")],
        );
        let client: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into();
        let send = |signed: &str| {
            client
                .post(proxy.url("/v1/messages"))
                .header("Content-Type", "application/json")
                .send(request(signed).as_bytes())
                .unwrap()
        };
        let okay = send(THINKING);
        assert_eq!(okay.status(), 200);
        body_text(okay);
        let before = received.lock().unwrap().clone();
        let forwarded = std::str::from_utf8(&before).unwrap();
        assert!(forwarded.contains(THINKING));
        assert!(!forwarded.contains(ORDINARY));

        for signed in [
            format!(r#"{{"type":"\u0074hinking","thinking":"{PROTECTED}","signature":"fixture"}}"#),
            format!(r#"{{"type":"redacted_thinking","data":"{PROTECTED}"}}"#),
        ] {
            let refused = send(&signed);
            assert_eq!(
                refused.status(),
                422,
                "must not rewrite or forward a protected credential"
            );
            assert!(!body_text(refused).contains(PROTECTED));
            assert_eq!(
                *received.lock().unwrap(),
                before,
                "the rejected body must not reach upstream"
            );
        }
    }
}

#[test]
fn anthropic_tool_compression_keeps_an_adjacent_signed_thinking_block_exact() {
    const THINKING: &str =
        r#"{ "type":"thinking", "thinking":"fixture\/\u0061", "signature":"sig\/\u0062" }"#;
    let rows = vec![serde_json::json!({"name": "fixture", "status": "complete", "value": 17}); 100];
    let text = serde_json::to_string(&serde_json::to_string_pretty(&rows).unwrap()).unwrap();
    let wire = format!(
        r#"{{"model":"claude-sonnet-4-6","max_tokens":32,"messages":[
        {{"role":"user","content":"Read the local fixture."}},
        {{"role":"assistant","content":[{THINKING},{{"type":"tool_use","id":"toolu_fixture","name":"read","input":{{}}}}]}},
        {{"role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu_fixture","content":[{{"type":"text","text":{text}}}]}}]}}
    ]}}"#
    );
    let (upstream, received) = spawn_echo_upstream();
    // Exercise signed-block fidelity, not optional deadline fallback on busy runners.
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{upstream}"),
        &[],
        &[("TOKENFOLD_POLICY_DEADLINE_MS", "10000")],
    );
    let reply = ureq::post(proxy.url("/v1/messages"))
        .header("Content-Type", "application/json")
        .send(wire.as_bytes())
        .unwrap();
    assert_eq!(body_text(reply), r#"{"echo":true}"#);
    let forwarded = received.lock().unwrap();
    assert!(
        forwarded.len() < wire.len(),
        "eligible tool result should still shrink: {}",
        proxy.stderr_snapshot()
    );
    assert!(std::str::from_utf8(&forwarded).unwrap().contains(THINKING));
}

#[test]
fn anthropic_forwarding_without_system_uses_registered_tokenizer() {
    let dir = unique_temp_path("anthropic_deadline_model");
    std::fs::create_dir(&dir).unwrap();
    let table = dir.join("models.toml");
    std::fs::write(
        &table,
        r#"[models."local-messages-alias"]
provider = "anthropic"
tokenizer = "cl100k_base"
is_exact = false
context_tokens = 1000000
max_output_tokens = 128000
"#,
    )
    .unwrap();
    let (upstream, received) = spawn_echo_upstream();
    let proxy = ProxyProcess::start_with_env(
        &format!("http://{upstream}"),
        LEGACY_ENVELOPE,
        &[
            ("TOKENFOLD_POLICY_DEADLINE_MS", "0"),
            ("TOKENFOLD_CONFIG_DIR", dir.to_str().unwrap()),
        ],
    );
    let raw = r#"{ "model":"local-messages-alias", "max_tokens":256, "messages":[
        { "role":"user", "content":"sk-TESTONLY0123456789abcdefghijkl" },
        { "role":"assistant", "content":[
            { "type":"thinking", "thinking":"keep\/\u0061", "signature":"sig\/\u0062" }
        ] }
    ] }"#;
    let response = ureq::post(proxy.url("/v1/messages"))
        .header("Content-Type", "application/json")
        .send(raw.as_bytes())
        .unwrap();
    let skip_reason = response.headers()["x-tokenfold-skip-reason"].clone();
    let body = body_text(response);
    let events = wait_for_events(&proxy, 1);
    drop(proxy);
    std::fs::remove_file(table).unwrap();
    std::fs::remove_dir(dir).unwrap();

    assert_eq!(skip_reason, "deadline");
    assert_eq!(body, r#"{"echo":true}"#);
    assert_eq!(
        *received.lock().unwrap(),
        raw.replace("sk-TESTONLY0123456789abcdefghijkl", "[REDACTED:api_key]")
            .into_bytes()
    );
    let basis = events[0].estimator.as_ref().unwrap();
    assert_eq!(basis.model.as_deref(), Some("cl100k_base"));
    assert!(!basis.is_exact);
}

#[test]
fn claude_and_gemini_local_usage_is_estimated_but_provider_usage_is_untouched() {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(
        &format!("http://{}", upstream.server_addr()),
        LEGACY_ENVELOPE,
    );
    let provider = thread::spawn(move || {
        for _ in 0..2 {
            let mut request = upstream
                .recv_timeout(Duration::from_secs(6))
                .unwrap()
                .unwrap();
            std::io::copy(request.as_reader(), &mut std::io::sink()).unwrap();
            request
                .respond(
                    Response::from_string(
                        r#"{"usage":{"prompt_tokens":12,"completion_tokens":3}}"#,
                    )
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
                )
                .unwrap();
        }
    });
    let cases = [
        ("/v1/messages", "claude-sonnet-test"),
        ("/v1/chat/completions", "gemini-test"),
    ];
    for (path, model) in cases {
        let response = ureq::post(proxy.url(path))
            .header("Content-Type", "application/json")
            .send(&chat_request(model, false))
            .unwrap();
        assert!(body_text(response).contains("prompt_tokens"));
    }
    provider.join().unwrap();
    let events = wait_for_events(&proxy, cases.len());
    assert_eq!(events.len(), cases.len());
    for (event, (_, model)) in events.into_iter().zip(cases) {
        assert_eq!(
            event.model,
            Some(ModelResolution::Unknown {
                requested: model.into()
            })
        );
        assert!(!event.estimator.unwrap().is_exact, "{model}");
        assert!(event.local_before_tokens.is_some());
        assert_eq!(event.provider_usage.unwrap().prompt_tokens, Some(12));
    }
}

const P20_MODEL: &str = "gemini-unregistered-p20-fixture";
const P20_GENERATE: &str =
    "/v1beta/models/gemini-unregistered-p20-fixture:generateContent?fixture=kept";
const P20_USAGE: &str = r#"{ "usageMetadata":{"promptTokenCount":11,"candidatesTokenCount":7,"cachedContentTokenCount":0,"thoughtsTokenCount":3,"toolUsePromptTokenCount":5,"totalTokenCount":26}, "responseId":"keep\/\u0062" }"#;

fn p20_gemini_request() -> (String, String) {
    let template = r#"{
      "model":"gpt-4o",
      "contents":[
        { "role":"model", "parts":[{"functionCall":{"id":"earlier","name":"query","args":{}},"thoughtSignature":"earlier\/\u0061"}] },
        { "role":"user", "parts":[{"functionResponse":{"id":"earlier","name":"query","response":{  "status" : "older\/response"  }}}] },
        { "role":"model", "parts":[{"functionCall":{"id":"latest","name":"query","args":{ "number":1e+02 }},"thoughtSignature":"latest\/\u0062"}] },
        { "role":"user", "parts":[{"functionResponse":{"id":"latest","name":"query","response":LATEST_UNIT}}, {"text":"Keep  exactly"}] }
      ],
      "systemInstruction":{"parts":[{"text":"system\/\u0063"}]},
      "cachedContent":"cachedContents\/opaque"
    }"#;
    let unit = r#"{"output":{"number":1e+02,"escaped":"\u0061\/b"}}"#;
    let pretty_unit = format!("{{{}{}}}", "\r\n  \t".repeat(72), &unit[1..unit.len() - 1]);
    (
        template.replace("LATEST_UNIT", &pretty_unit),
        template.replace("LATEST_UNIT", unit),
    )
}

fn p20_echo(upstream: tiny_http::Server, expected: Vec<String>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        for body in expected {
            let mut request = upstream
                .recv_timeout(Duration::from_secs(6))
                .unwrap()
                .unwrap();
            assert_eq!(request.method().as_str(), "POST");
            assert_eq!(request.url(), P20_GENERATE);
            assert!(
                !request
                    .headers()
                    .iter()
                    .any(|header| header.field.equiv("X-TokenFold-Store-Originals"))
            );
            let mut received = Vec::new();
            request.as_reader().read_to_end(&mut received).unwrap();
            assert_eq!(received, body.as_bytes());
            request
                .respond(
                    Response::from_string(P20_USAGE).with_header(
                        Header::from_bytes("Content-Type", "application/json").unwrap(),
                    ),
                )
                .unwrap();
        }
    })
}

#[test]
fn p20_gemini_token_opt_in_rewrites_only_latest_unsigned_result_and_keeps_usage() {
    let (original, expected) = p20_gemini_request();
    assert!(expected.len() < original.len());
    let signed = original.replace(
        r#"{"functionResponse":{"id":"latest""#,
        r#"{"thoughtSignature":"signed\/latest","functionResponse":{"id":"latest""#,
    );
    assert_ne!(signed, original);
    let snake = original.replace("\"systemInstruction\"", "\"system_instruction\"");
    let snake_expected = expected.replace("\"systemInstruction\"", "\"system_instruction\"");
    assert_ne!(snake, original);
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}", upstream.server_addr());
    let route = format!("/v1beta={url},name=google,provider=gemini");
    let storage = unique_temp_path("p20_no_reversible_store");
    let proxy = ProxyProcess::start(
        &url,
        &[
            "--no-env-proxy",
            "--route",
            &route,
            "--cache-mode",
            "token",
            "--fidelity",
            "reversible",
            "--retrieval-store-path",
            storage.to_str().unwrap(),
        ],
    );
    let provider = p20_echo(upstream, vec![expected, signed.clone(), snake_expected]);
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .into();
    for input in [original, signed, snake] {
        let response = client
            .post(proxy.url(P20_GENERATE))
            .header("Content-Type", "application/json")
            .header("X-TokenFold-Store-Originals", "true")
            .send(input.as_bytes())
            .unwrap();
        assert_eq!(body_text(response), P20_USAGE);
    }
    provider.join().unwrap();
    let events = wait_for_events(&proxy, 3);
    assert_eq!(events.len(), 3);
    let event = &events[0];
    assert_eq!(event.provider_label.as_deref(), Some("gemini"));
    assert_eq!(
        event.model,
        Some(ModelResolution::Unknown {
            requested: P20_MODEL.into()
        })
    );
    assert!(event.local_before_tokens.unwrap() > event.local_after_tokens.unwrap());
    assert!(!event.estimator.as_ref().unwrap().is_exact);
    assert_eq!(event.usage_disposition, UsageDisposition::Reported);
    let usage = event.provider_usage.unwrap();
    assert_eq!(
        (
            usage.prompt_tokens,
            usage.completion_tokens,
            usage.total_tokens
        ),
        (Some(11), Some(7), Some(26))
    );
    assert!(
        !storage.exists(),
        "Gemini cannot publish reversible originals"
    );
}

#[test]
fn p20_gemini_stays_byte_identical_without_both_token_mode_and_route_label() {
    let (body, _) = p20_gemini_request();
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}", upstream.server_addr());
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .into();
    let stable = ProxyProcess::start(&url, &["--no-env-proxy", "--upstream-provider", "gemini"]);
    let unlabelled = ProxyProcess::start(&url, &["--no-env-proxy", "--cache-mode", "token"]);
    let provider = p20_echo(upstream, vec![body.clone(), body.clone()]);
    for proxy in [&stable, &unlabelled] {
        let response = client
            .post(proxy.url(P20_GENERATE))
            .header("Content-Type", "application/json")
            .send(body.as_bytes())
            .unwrap();
        assert_eq!(body_text(response), P20_USAGE);
        let events = wait_for_events(proxy, 1);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].usage_disposition, UsageDisposition::Reported);
    }
    provider.join().unwrap();
}

#[test]
fn p20_gemini_stable_replays_original_exchange_prefix_across_proxy_restart() {
    const SESSION: &str = "stable-gemini-session-fixture";
    const CREDENTIAL: &str = "stable-gemini-loopback-key-fixture";
    const BEFORE: &str =
        r#"{ "system_instruction":{"parts":[{"text":"keep\/\u0061"}]}, "contents":["#;
    const AFTER: &str = r#"], "cachedContent":"cachedContents\/fixture" }"#;
    const OLD_SIGNATURE: &str = r#"old-signed\/\u0062"#;
    const NEW_SIGNATURE: &str = r#"new-signed\/\u0063"#;
    let exchange = |id: &str, signature: &str, result: &str| {
        r#"{"role":"model","parts":[{"functionCall":{"id":"CALL_SLOT","name":"lookup","args":{ "number":1e+02 }},"thoughtSignature":"SIGNATURE_SLOT"}]},{"role":"user","parts":[{"functionResponse":{"id":"CALL_SLOT","name":"lookup","response":RESPONSE_SLOT}}]}"#
            .replace("CALL_SLOT", id)
            .replace("SIGNATURE_SLOT", signature)
            .replace("RESPONSE_SLOT", result)
    };
    let pad = "\r\n  \t".repeat(72);
    let old_raw = exchange(
        "fixture_call_a",
        OLD_SIGNATURE,
        &format!(r#"{{{pad}"value" : "old\/result"}}"#),
    );
    let new_raw = exchange(
        "fixture_call_b",
        NEW_SIGNATURE,
        &format!(r#"{{{pad}"value" : "fresh\/result"}}"#),
    );
    let old_folded = exchange(
        "fixture_call_a",
        OLD_SIGNATURE,
        r#"{"value":"old\/result"}"#,
    );
    let new_folded = exchange(
        "fixture_call_b",
        NEW_SIGNATURE,
        r#"{"value":"fresh\/result"}"#,
    );
    let baseline = format!("{BEFORE}{old_raw}{AFTER}");
    let advanced = format!("{BEFORE}{old_raw},{new_raw}{AFTER}");
    let (upstream, received) = spawn_echo_upstream_for(3);
    let root = unique_temp_path("stable_gemini_restart");
    let ledger = root.join("commitments.json");
    let exclusions = root.join("protected-tool.toml");
    let start = |config: Option<&Path>| {
        let mut args = vec![
            "--no-env-proxy",
            "--upstream-provider",
            "gemini",
            "--cache-mode",
            "stable",
            "--workers",
            "1",
            "--retrieval-backend",
            "memory",
            "--max-compress-bytes",
            "4096",
            "--observation-ledger-path",
            ledger.to_str().unwrap(),
        ];
        if let Some(config) = config {
            args.extend(["--config", config.to_str().unwrap()]);
        }
        ProxyProcess::start(&format!("http://{upstream}"), &args)
    };
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .into();
    let send = |proxy: &ProxyProcess, raw: &str, bypass: bool| {
        let request = client
            .post(proxy.url(P20_GENERATE))
            .header("Content-Type", "application/json")
            .header("X-TokenFold-Session-Id", SESSION)
            .header("X-Goog-Api-Key", CREDENTIAL);
        let request = if bypass {
            request.header("X-TokenFold-Bypass", "true")
        } else {
            request
        };
        request.send(raw.as_bytes()).unwrap()
    };
    let forward = |proxy: &ProxyProcess, raw: &str| {
        assert_eq!(body_text(send(proxy, raw, false)), r#"{"echo":true}"#);
        received.lock().unwrap().clone()
    };

    let proxy = start(None);
    let first = forward(&proxy, &baseline);
    drop(proxy);
    let durable_before_restart = std::fs::read(&ledger).ok();
    let proxy = start(None);
    // The native signature has the same decoded value in the first case, but its wire changed.
    for (context, drifted) in [
        (
            "signature spelling",
            advanced.replacen(OLD_SIGNATURE, r#"old-signed\/b"#, 1),
        ),
        ("call arguments", advanced.replacen("1e+02", "2e+02", 1)),
    ] {
        assert_ne!(drifted, advanced);
        let refused = send(&proxy, &drifted, false);
        assert_eq!(
            refused.status(),
            409,
            "changed prior {context} must be refused"
        );
        assert_eq!(
            *received.lock().unwrap(),
            first,
            "changed prior {context} reached the provider"
        );
        assert_eq!(
            std::fs::read(&ledger).ok(),
            durable_before_restart,
            "changed prior {context} altered the committed frontier"
        );
    }
    let second = forward(&proxy, &advanced);
    let big = format!(
        r#"{BEFORE}{old_raw},{new_raw},{{"role":"user","parts":[{{"text":"{}"}}]}}{AFTER}"#,
        "x".repeat(4096)
    );
    let refused = send(&proxy, &big, false);
    assert_eq!(
        refused.status(),
        409,
        "must not bypass replay after crossing the cap"
    );
    assert_eq!(
        *received.lock().unwrap(),
        second,
        "refused growth reached the provider"
    );
    assert_eq!(body_text(send(&proxy, &advanced, true)), r#"{"echo":true}"#);
    assert_eq!(
        *received.lock().unwrap(),
        advanced.as_bytes(),
        "explicit bypass opts out of replay"
    );
    drop(proxy);
    std::fs::write(&exclusions, "[policy]\nexclude_tools = ['lookup']\n").unwrap();
    let proxy = start(Some(&exclusions));
    assert_eq!(
        send(&proxy, &advanced, false).status(),
        409,
        "old raw replay may not rewrite a newly excluded tool"
    );
    drop(proxy);
    for path in [&ledger, &ledger.with_extension("ledger-lock"), &exclusions] {
        if path.is_file() {
            std::fs::remove_file(path).unwrap();
        }
    }
    std::fs::remove_dir(&root).unwrap();

    let expected_first = format!("{BEFORE}{old_folded}{AFTER}");
    assert_eq!(
        first,
        expected_first.as_bytes(),
        "first rewrite must be non-vacuous"
    );
    let snapshot = durable_before_restart.expect("first rewrite was not durably committed");
    let snapshot = String::from_utf8(snapshot).unwrap();
    for private in ["old-signed", "old\\/result", SESSION, CREDENTIAL] {
        assert!(!snapshot.contains(private), "ledger carried private bytes");
    }
    let prior = first.strip_suffix(AFTER.as_bytes()).unwrap();
    let tail = second
        .strip_prefix(prior)
        .expect("previous upstream wire prefix changed");
    assert_eq!(tail, format!(",{new_folded}{AFTER}").as_bytes());
}

#[test]
fn p20_gemini_refuses_secret_shaped_signature_without_egress_or_echo() {
    let (body, _) = p20_gemini_request();
    assert_p20_secret_refused(p20_secret_canaries().map(|canary| {
        let request = body.replace(r#"latest\/\u0062"#, canary);
        assert_ne!(request, body);
        request
    }));
}

const P20_CAMEL_SYSTEM: &str = r#""systemInstruction":{"parts":[{"text":"system\/\u0063"}]}"#;

fn p20_secret_canaries() -> [&'static str; 2] {
    [
        "sk-proj-synthetic_example-project-key",
        r#"\u0073k-proj-synthetic_example-project-key"#,
    ]
}

fn p20_snake_system_signature(signature: &str) -> String {
    format!(
        r#""system_instruction":{{"parts":[{{"text":"private thought","thought":true,"thought_signature":"{signature}"}}]}}"#
    )
}

#[test]
fn p20_gemini_refuses_secret_in_snake_case_system_instruction() {
    let (body, _) = p20_gemini_request();
    assert_p20_secret_refused(p20_secret_canaries().map(|canary| {
        let request = body.replace(P20_CAMEL_SYSTEM, &p20_snake_system_signature(canary));
        assert_ne!(request, body);
        request
    }));
}

#[test]
fn p20_gemini_refuses_masking_with_ambiguous_system_instruction_aliases() {
    let (body, _) = p20_gemini_request();
    let dual = |signature: &str| {
        let both = format!(
            "{P20_CAMEL_SYSTEM},{}",
            p20_snake_system_signature(signature)
        );
        let request = body.replace(P20_CAMEL_SYSTEM, &both);
        assert_ne!(request, body);
        request
    };
    let mut requests = p20_secret_canaries().map(dual).to_vec();
    requests.push(dual("benign-signature").replace("Keep  exactly", p20_secret_canaries()[0]));
    assert_p20_secret_refused(requests);
}

#[test]
fn p20_gemini_refuses_escaped_protected_secret_when_shape_proof_fails() {
    let (body, _) = p20_gemini_request();
    let escaped = p20_secret_canaries()[1];
    let contents = format!(
        r#""\u0063ontents":[{{"role":"model","parts":[{{"text":"private thought","thoughtSignature":"{escaped}"}}]}}],"contents":["#
    );
    let signature =
        format!(r#""thoughtSignature":"{escaped}","thought\u0053ignature":"benign-signature""#);
    let duplicate_contents = body.replacen(r#""contents":["#, &contents, 1);
    let duplicate_signature =
        body.replacen(r#""thoughtSignature":"latest\/\u0062""#, &signature, 1);
    assert_ne!(duplicate_contents, body);
    assert_ne!(duplicate_signature, body);
    assert_p20_secret_refused([duplicate_contents, duplicate_signature]);
}

fn assert_p20_secret_refused(requests: impl IntoIterator<Item = String>) {
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(
        &format!("http://{}", upstream.server_addr()),
        &[
            "--no-env-proxy",
            "--upstream-provider",
            "gemini",
            "--cache-mode",
            "token",
        ],
    );
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(4)))
        .build()
        .into();
    for request in requests {
        let response = client
            .post(proxy.url(P20_GENERATE))
            .header("Content-Type", "application/json")
            .send(request.as_bytes())
            .unwrap();
        assert_eq!(response.status(), 422);
        assert!(!body_text(response).contains("synthetic_example"));
    }
    assert!(!proxy.stderr_snapshot().contains("synthetic_example"));
    assert!(
        upstream
            .recv_timeout(Duration::from_millis(100))
            .unwrap()
            .is_none()
    );
}

#[test]
fn gemini_usage_is_reported_only_on_exact_native_generation_routes() {
    use tokenfold_core::measurement::ProviderUsage;

    const REQUEST: &str = r#"{ "contents":[{"role":"user","parts":[{"text":"keep\/\u0061"}]}] }"#;
    const GENERATE: &str = "/v1beta/models/gemini-2.5-flash:generateContent";
    const USAGE: &str = r#"{ "usageMetadata":{"promptTokenCount":11,"candidatesTokenCount":7,"cachedContentTokenCount":0,"thoughtsTokenCount":3,"toolUsePromptTokenCount":5,"totalTokenCount":26}, "responseId":"keep\/\u0062" }"#;
    let usage = ProviderUsage {
        prompt_tokens: Some(11),
        completion_tokens: Some(7),
        total_tokens: Some(26),
        cache_read_tokens: Some(0),
        reasoning_tokens: Some(3),
        ..ProviderUsage::default()
    };
    let cases = [
        (
            "POST",
            "/v1beta/models/gemini-2.5-flash:generateContent?fixture=1",
            USAGE,
            UsageDisposition::Reported,
            Some(usage),
        ),
        ("GET", GENERATE, USAGE, UsageDisposition::Absent, None),
        (
            "POST",
            "/compat/v1beta/models/gemini-2.5-flash:generateContent",
            USAGE,
            UsageDisposition::Absent,
            None,
        ),
        (
            "POST",
            "/v1beta/models/team/gemini-2.5-flash:generateContent",
            USAGE,
            UsageDisposition::Absent,
            None,
        ),
        (
            "POST",
            "/v1beta/models/gemini-2.5-flash:generateContent/",
            USAGE,
            UsageDisposition::Absent,
            None,
        ),
        (
            "POST",
            GENERATE,
            r#"{"nested":{"usageMetadata":{"totalTokenCount":26}}}"#,
            UsageDisposition::Absent,
            None,
        ),
        (
            "POST",
            GENERATE,
            r#"{"usageMetadata":{"promptTokenCount":11,"candidatesTokenCount":7,"thoughtsTokenCount":3}}"#,
            UsageDisposition::Malformed,
            None,
        ),
        (
            "POST",
            GENERATE,
            r#"{"usageMetadata":{"promptTokenCount":-1,"totalTokenCount":26}}"#,
            UsageDisposition::Malformed,
            None,
        ),
        (
            "POST",
            GENERATE,
            r#"{"usageMetadata":{"totalTokenCount":25,"totalTokenCount":26}}"#,
            UsageDisposition::Malformed,
            None,
        ),
        (
            "POST",
            GENERATE,
            r#"{"usageMetadata":{"promptTokenCount":11,"candidatesTokenCount":7,"thoughtsTokenCount":3,"totalTokenCount":20}}"#,
            UsageDisposition::Malformed,
            None,
        ),
        (
            "POST",
            GENERATE,
            r#"{"usageMetadata":{"promptTokenCount":11,"cachedContentTokenCount":12,"totalTokenCount":26}}"#,
            UsageDisposition::Malformed,
            None,
        ),
        (
            "POST",
            GENERATE,
            r#"{"usageMetadata":{"cachedContentTokenCount":8,"candidatesTokenCount":7,"totalTokenCount":10}}"#,
            UsageDisposition::Malformed,
            None,
        ),
    ];
    let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy = ProxyProcess::start(
        &format!("http://{}", upstream.server_addr()),
        &["--no-env-proxy"],
    );
    let provider =
        thread::spawn(move || {
            for (method, path, body, ..) in cases {
                let mut request = upstream
                    .recv_timeout(Duration::from_secs(6))
                    .unwrap()
                    .unwrap();
                assert_eq!(request.method().as_str(), method);
                assert_eq!(request.url(), path);
                let mut received = Vec::new();
                request.as_reader().read_to_end(&mut received).unwrap();
                assert_eq!(
                    received,
                    if method == "POST" {
                        REQUEST.as_bytes()
                    } else {
                        b""
                    }
                );
                request
                    .respond(Response::from_string(body).with_header(
                        Header::from_bytes("Content-Type", "application/json").unwrap(),
                    ))
                    .unwrap();
            }
        });
    let client: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .into();
    for (method, path, body, ..) in cases {
        let response = if method == "POST" {
            client
                .post(proxy.url(path))
                .header("Content-Type", "application/json")
                .send(REQUEST.as_bytes())
        } else {
            client.get(proxy.url(path)).call()
        }
        .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(body_text(response), body, "{method} {path}");
    }
    provider.join().unwrap();
    let events = wait_for_events(&proxy, cases.len());
    assert_eq!(events.len(), cases.len());
    for (event, (method, path, body, disposition, usage)) in events.into_iter().zip(cases) {
        assert_eq!(event.completion, CompletionState::Completed);
        assert_eq!(event.upstream_status, Some(200));
        assert_eq!(
            event.usage_disposition, disposition,
            "{method} {path}: {body}"
        );
        assert_eq!(event.provider_usage, usage, "{method} {path}: {body}");
        assert_eq!(event.provider_delta_tokens, None);
    }
}

#[test]
fn gemini_stream_merges_usage_snapshots_without_rewriting_events() {
    let chunks = vec![
        "data: {\"usageMetadata\":{\"promptTokenCount\":11,\"cachedContentTokenCount\":4}}\r\n\r\n",
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"keep\\/\\u0062\"}]}}]}\n\n",
        "data: {\"usageMetadata\":{\"candidatesTokenCount\":7,\"thoughtsTokenCount\":0,\"totalTokenCount\":18}}\n\n",
        "data: {\"usageMetadata\":{\"candidatesTokenCount\":7,\"thoughtsTokenCount\":0,\"totalTokenCount\":18}}\n\n",
    ];
    let expected = chunks.concat();
    let upstream = spawn_sse_upstream(chunks);
    let proxy = ProxyProcess::start(&format!("http://{upstream}"), &["--no-env-proxy"]);
    let reply =
        ureq::post(proxy.url("/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"))
            .header("Content-Type", "application/json")
            .send(br#"{"contents":[{"role":"user","parts":[{"text":"fixture"}]}]}"#)
            .unwrap();
    assert_eq!(reply.status(), 200);
    assert_eq!(body_text(reply), expected);

    let events = wait_for_events(&proxy, 1);
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(event.completion, CompletionState::Completed);
    assert_eq!(event.usage_disposition, UsageDisposition::Reported);
    let usage = event.provider_usage.unwrap();
    assert_eq!(usage.prompt_tokens, Some(11));
    assert_eq!(usage.completion_tokens, Some(7));
    assert_eq!(usage.cache_read_tokens, Some(4));
    assert_eq!(usage.reasoning_tokens, Some(0));
    assert_eq!(usage.total_tokens, Some(18)); // Cache reads are included in prompt tokens.
    assert_eq!(usage.cache_write_tokens, None);
}

#[test]
fn gemini_stream_does_not_reuse_an_earlier_total_after_usage_changes() {
    for restore in [false, true] {
        let mut chunks = vec![
            "data: {\"usageMetadata\":{\"promptTokenCount\":10,\"totalTokenCount\":10}}\n\n",
            "data: {\"usageMetadata\":{\"candidatesTokenCount\":7}}\n\n",
        ];
        if restore {
            chunks.push("data: {\"usageMetadata\":{\"totalTokenCount\":20}}\n\n");
        }
        // A subsequent event without usage does not change the latest usage attestation.
        chunks.push("data: {\"candidates\":[]}\n\n");
        let expected = chunks.concat();
        let upstream = spawn_sse_upstream(chunks);
        let proxy = ProxyProcess::start(&format!("http://{upstream}"), &["--no-env-proxy"]);
        let reply =
            ureq::post(proxy.url("/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"))
                .header("Content-Type", "application/json")
                .send(br#"{"contents":[{"role":"user","parts":[{"text":"fixture"}]}]}"#)
                .unwrap();
        assert_eq!(body_text(reply), expected);

        let events = wait_for_events(&proxy, 1);
        assert_eq!(events.len(), 1);
        let event = &events[0];
        if restore {
            assert_eq!(event.usage_disposition, UsageDisposition::Reported);
            let usage = event.provider_usage.unwrap();
            assert_eq!(usage.prompt_tokens, Some(10));
            assert_eq!(usage.completion_tokens, Some(7));
            assert_eq!(usage.total_tokens, Some(20));
        } else {
            assert_eq!(event.usage_disposition, UsageDisposition::Malformed);
            assert_eq!(event.provider_usage, None);
        }
    }
}

#[test]
fn vertex_express_stream_keeps_wire_and_reports_gemini_usage() {
    let data = "data: {\"usageMetadata\":{\"totalTokenCount\":12}}\n\n";
    let upstream = spawn_sse_upstream(vec![data]);
    let proxy = ProxyProcess::start(
        &format!("http://{upstream}"),
        &["--no-env-proxy", "--upstream-provider", "gemini"],
    );
    let reply =
        ureq::post(proxy.url(
            "/v1beta1/publishers/google/models/gemini-2.5-flash:streamGenerateContent?alt=sse",
        ))
        .header("Content-Type", "application/json")
        .send(br#"{"contents":[{"role":"user","parts":[{"text":"fixture"}]}]}"#)
        .unwrap();
    assert_eq!(body_text(reply), data);
    let events = wait_for_events(&proxy, 1);
    assert_eq!(events[0].provider_usage.unwrap().total_tokens, Some(12));
}

#[test]
fn gemini_usage_does_not_treat_two_data_lines_as_two_events() {
    let chunks = vec![
        "data: {\"usageMetadata\":{\"totalTokenCount\":10}}\r\n",
        ": comment within the same event\r\n",
        " \r\n", // A whitespace field is not an empty SSE separator.
        "data: {\"usageMetadata\":{\"totalTokenCount\":20}}\r\n\r\n",
    ];
    let expected = chunks.concat();
    let upstream = spawn_sse_upstream(chunks);
    let proxy = ProxyProcess::start(&format!("http://{upstream}"), &["--no-env-proxy"]);
    let reply =
        ureq::post(proxy.url("/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"))
            .header("Content-Type", "application/json")
            .send(br#"{"contents":[{"role":"user","parts":[{"text":"fixture"}]}]}"#)
            .unwrap();
    assert_eq!(body_text(reply), expected);
    let events = wait_for_events(&proxy, 1);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].usage_disposition, UsageDisposition::Malformed);
    assert_eq!(events[0].provider_usage, None);
}

#[test]
fn gemini_usage_requires_a_blank_line_to_complete_the_sse_event() {
    for (chunks, disposition, total) in [
        (
            vec!["data: {\"usageMetadata\":{\"totalTokenCount\":20}}\n"],
            UsageDisposition::Malformed,
            None,
        ),
        (
            vec![
                "data: {\"usageMetadata\":{\"totalTokenCount\":20}}\r\n\r\n",
                "data\r",
            ],
            UsageDisposition::Malformed,
            None,
        ),
        (
            vec![
                "data: {\"usageMetadata\":{\"totalTokenCount\":20}}\n\n",
                "data: {\"candidates\":[]}\n\n",
            ],
            UsageDisposition::Reported,
            Some(20),
        ),
    ] {
        let expected = chunks.concat();
        let upstream = spawn_sse_upstream(chunks);
        let proxy = ProxyProcess::start(&format!("http://{upstream}"), &["--no-env-proxy"]);
        let reply =
            ureq::post(proxy.url("/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"))
                .header("Content-Type", "application/json")
                .send(br#"{"contents":[{"role":"user","parts":[{"text":"fixture"}]}]}"#)
                .unwrap();
        assert_eq!(body_text(reply), expected);
        let events = wait_for_events(&proxy, 1);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].usage_disposition, disposition);
        assert_eq!(
            events[0]
                .provider_usage
                .and_then(|usage| usage.total_tokens),
            total
        );
    }
}

#[test]
fn gemini_usage_respects_the_advertised_response_framing() {
    for (content_type, body, disposition) in [
        (
            "application/json",
            "data: {\"usageMetadata\":{\"totalTokenCount\":26}}\n\n",
            UsageDisposition::Malformed,
        ),
        (
            "text/event-stream",
            "{\"usageMetadata\":{\"totalTokenCount\":26}}\n\n",
            UsageDisposition::Absent,
        ),
    ] {
        let upstream = spawn_json_upstream(body, content_type);
        let proxy = ProxyProcess::start(&format!("http://{upstream}"), &["--no-env-proxy"]);
        let reply = ureq::post(proxy.url("/v1beta/models/gemini-2.5-flash:generateContent"))
            .header("Content-Type", "application/json")
            .send(br#"{"contents":[{"role":"user","parts":[{"text":"fixture"}]}]}"#)
            .unwrap();
        assert_eq!(body_text(reply), body);
        let events = wait_for_events(&proxy, 1);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].usage_disposition, disposition, "{content_type}");
        assert_eq!(events[0].provider_usage, None, "{content_type}");
    }
}

#[test]
fn a_malformed_usage_payload_disables_accounting_without_breaking_the_stream() {
    for malformed in [
        "data: {truncated\n\n",
        "data: {\"usage\":{\"prompt_tokens\":7,\"prompt_tokens_details\":{\"cached_tokens\":-1}}}\n\n",
    ] {
        let chunks = vec![
            "data: {\"usage\":{\"total_tokens\":7}}\n\n",
            malformed,
            "data: [DONE]\n\n",
        ];
        let expected = chunks.concat();
        let upstream_addr = spawn_sse_upstream(chunks);
        let proxy = ProxyProcess::start(&format!("http://{upstream_addr}"), &[]);
        let response = ureq::post(proxy.url("/v1/chat/completions"))
            .header("Content-Type", "application/json")
            .send(&chat_request("gpt-4o", true))
            .unwrap();
        assert_eq!(body_text(response), expected);

        let events = wait_for_events(&proxy, 1);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].usage_disposition, UsageDisposition::Malformed);
        assert_eq!(events[0].provider_usage, None);
        assert_eq!(events[0].completion, CompletionState::Completed);
    }
}

#[test]
fn an_upstream_connect_failure_still_emits_one_terminal_event() {
    let proxy = ProxyProcess::start(&format!("http://{}", free_addr()), LEGACY_ENVELOPE);
    let result = ureq::post(proxy.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .send(&chat_request("qwen2.5:7b", false));
    match result.unwrap_err() {
        ureq::Error::StatusCode(502) => {}
        other => panic!("expected 502, got {other:?}"),
    }

    let events = wait_for_events(&proxy, 1);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].feature_digest, Some(host_feature_digest(&proxy)));
    assert_eq!(events[0].completion, CompletionState::Failed);
    assert_eq!(events[0].upstream_status, None);
    assert_eq!(events[0].usage_disposition, UsageDisposition::Absent);
    assert_eq!(events[0].provider_usage, None);
    // The local stage still ran, so a failed round trip is still accounted for.
    assert!(events[0].local_after_tokens.is_some());
    assert_eq!(
        events[0].model,
        Some(ModelResolution::Unknown {
            requested: "qwen2.5:7b".to_string()
        })
    );
}
