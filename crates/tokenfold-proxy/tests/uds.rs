#[cfg(windows)]
#[test]
fn unix_socket_option_reports_that_windows_is_unsupported() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_tokenfold-proxy"))
        .args(["--uds", "unused.sock", "--upstream", "http://127.0.0.1:1"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    assert!(
        stderr.contains("--uds") && stderr.contains("windows"),
        "{stderr}"
    );
}

#[test]
fn unix_socket_conflicts_with_tcp_bind_healthcheck_and_launcher_protocol() {
    let binary = env!("CARGO_BIN_EXE_tokenfold-proxy");
    for (flag, extra) in [
        ("--bind", &["127.0.0.1:0"][..]),
        ("--healthcheck", &[][..]),
        ("--launch-stdio", &[][..]),
    ] {
        let output = std::process::Command::new(binary)
            .args(["--uds", "unused.sock", flag])
            .args(extra)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{flag}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("--uds") && stderr.contains(flag),
            "{stderr}"
        );
    }
}

#[cfg(unix)]
mod unix {
    use std::collections::HashSet;
    use std::fs::{self, DirBuilder};
    use std::io::{Read, Write};
    use std::os::unix::{
        fs::{DirBuilderExt, FileTypeExt, PermissionsExt, symlink},
        net::UnixStream,
    };
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::{
        Barrier,
        atomic::{AtomicU64, Ordering},
    };
    use std::thread;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    static NEXT_SCRATCH: AtomicU64 = AtomicU64::new(0);

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            // Keep the path short for Unix sockets; the clock need not distinguish threads.
            let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
                "tfu-{:x}-{:x}-{:x}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_secs(),
                NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed),
            ));
            DirBuilder::new().mode(0o700).create(&root).unwrap();
            Self(root)
        }

        fn proxy(&self, socket: &Path, upstream: &str) -> Command {
            let mut command = Command::new(env!("CARGO_BIN_EXE_tokenfold-proxy"));
            for (name, _) in std::env::vars_os() {
                if name.to_string_lossy().starts_with("TOKENFOLD_") {
                    command.env_remove(name);
                }
            }
            command
                .current_dir(&self.0)
                .env("TOKENFOLD_DATA_DIR", &self.0)
                .env("TOKENFOLD_CONFIG_DIR", self.0.join("config"))
                .env("TOKENFOLD_ANALYTICS_ENABLED", "false")
                .arg("--uds")
                .arg(socket)
                .args([
                    "--upstream",
                    upstream,
                    "--no-env-proxy",
                    "--workers",
                    "1",
                    "--retrieval-backend",
                    "memory",
                ]);
            command
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn concurrent_scratch_directories_are_distinct() {
        let gate = Barrier::new(4);
        let scratches = thread::scope(|scope| {
            let workers: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        gate.wait();
                        Scratch::new()
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .collect::<Vec<_>>()
        });
        let paths: HashSet<_> = scratches.iter().map(|scratch| &scratch.0).collect();
        assert_eq!(paths.len(), 4);
    }

    struct Running(Child);

    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn request(socket: &Path, path: &str, host: &str, extra: &str) -> (u16, String) {
        let mut stream = UnixStream::connect(socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            stream,
            "GET {path} HTTP/1.0\r\nHost: {host}\r\n{extra}Connection: close\r\n\r\n"
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").expect("an HTTP response");
        let status = headers
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        (status, body.into())
    }

    #[test]
    fn unix_listener_serves_traffic_and_shared_guards_without_registering_tcp() {
        let scratch = Scratch::new();
        let run = scratch.0.join("run");
        let socket = run.join("proxy.sock");
        let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", upstream.server_addr());
        let expected = r#"{"fake":"provider"}"#;
        let backend = thread::spawn(move || {
            let request = upstream
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
                .expect("forwarded request");
            assert_eq!(request.url(), "/v1/models?fixture=uds");
            request
                .respond(tiny_http::Response::from_string(expected))
                .unwrap();
        });
        let stderr = scratch.0.join("proxy.stderr");
        let mut child = Running(
            scratch
                .proxy(&socket, &origin)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(fs::File::create(&stderr).unwrap())
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if fs::read_to_string(&stderr)
                .unwrap()
                .contains("listening on")
            {
                break;
            }
            let status = child.0.try_wait().unwrap();
            assert!(
                status.is_none() && Instant::now() < deadline,
                "proxy failed to start: {:?}\n{}",
                status,
                fs::read_to_string(&stderr).unwrap()
            );
            thread::sleep(Duration::from_millis(10));
        }
        let meta = fs::symlink_metadata(&socket).unwrap();
        assert!(meta.file_type().is_socket());
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        assert_eq!(
            fs::metadata(&run).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::read_dir(&run).unwrap().count(),
            1,
            "only the socket belongs in the run directory"
        );
        let (status, health) = request(&socket, "/health", "localhost", "");
        assert_eq!(status, 200);
        let health: serde_json::Value = serde_json::from_str(&health).unwrap();
        assert_eq!(health["registered"], false);
        assert_eq!(request(&socket, "/metrics", "untrusted.invalid", "").0, 421);
        assert_eq!(
            request(
                &socket,
                "/metrics",
                "localhost",
                "Origin: http://untrusted.invalid\r\n"
            )
            .0,
            403
        );
        assert_eq!(request(&socket, "/metrics", "localhost", "").0, 200);
        assert_eq!(
            request(&socket, "/v1/models?fixture=uds", "localhost", ""),
            (200, expected.into())
        );
        backend.join().unwrap();

        assert!(
            Command::new("kill")
                .args(["-TERM", &child.0.id().to_string()])
                .status()
                .unwrap()
                .success()
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "proxy did not gracefully exit");
            thread::sleep(Duration::from_millis(10));
        };
        assert!(status.success());
        assert!(!socket.exists(), "graceful shutdown left a socket behind");
    }

    #[test]
    fn unix_socket_refuses_unsafe_paths_and_preserves_existing_entries() {
        let scratch = Scratch::new();
        let run = scratch.0.join("run");
        let outside = scratch.0.join("outside");
        let socket = run.join("proxy.sock");
        let start = |path: &Path| {
            scratch
                .proxy(path, "http://127.0.0.1:1")
                .args(["--idle-exit-secs", "1"])
                .output()
                .unwrap()
        };

        DirBuilder::new().mode(0o700).create(&outside).unwrap();
        assert_eq!(start(&outside.join("proxy.sock")).status.code(), Some(5));
        assert!(!outside.join("proxy.sock").exists());
        symlink(&outside, &run).unwrap();
        assert_eq!(start(&socket).status.code(), Some(5));
        assert!(fs::symlink_metadata(&run).unwrap().file_type().is_symlink());
        assert!(!outside.join("proxy.sock").exists());
        fs::remove_file(&run).unwrap();

        DirBuilder::new().mode(0o700).create(&run).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o770)).unwrap();
        assert_eq!(start(&socket).status.code(), Some(5));
        assert!(!socket.exists());
        assert_eq!(
            fs::metadata(&run).unwrap().permissions().mode() & 0o777,
            0o770
        );
        fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();

        // A private final directory does not cure an unsafe ancestor.
        fs::set_permissions(&scratch.0, fs::Permissions::from_mode(0o770)).unwrap();
        assert_eq!(start(&socket).status.code(), Some(5));
        assert!(!socket.exists());
        fs::set_permissions(&scratch.0, fs::Permissions::from_mode(0o700)).unwrap();

        fs::write(&socket, b"unrelated entry").unwrap();
        assert_eq!(start(&socket).status.code(), Some(6));
        assert_eq!(fs::read(&socket).unwrap(), b"unrelated entry");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn unix_socket_rejects_an_extended_acl_on_the_owner_only_parent() {
        let scratch = Scratch::new();
        let run = scratch.0.join("run");
        let socket = run.join("proxy.sock");
        DirBuilder::new().mode(0o700).create(&run).unwrap();
        let acl = Command::new("chmod")
            .args(["+a", "everyone allow search"])
            .arg(&run)
            .status()
            .unwrap();
        assert!(
            acl.success(),
            "could not construct a macOS extended ACL fixture"
        );
        assert_eq!(
            fs::metadata(&run).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let output = scratch
            .proxy(&socket, "http://127.0.0.1:1")
            .args(["--idle-exit-secs", "1"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(5));
        assert!(!socket.exists());
    }
}
