use std::env;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::Duration;

fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    let proxy = args.iter().any(|arg| arg == "--launch-stdio");
    let quiet = env::var("TOKENFOLD_TEST_QUIET_ENV").as_deref() == Ok("1");
    for (name, value) in [
        ("NO_COLOR", "1"),
        ("PAGER", "cat"),
        ("GIT_PAGER", "cat"),
        ("CARGO_TERM_PROGRESS_WHEN", "never"),
        ("NPM_CONFIG_PROGRESS", "false"),
        ("PIP_PROGRESS_BAR", "off"),
    ] {
        let expected = match (proxy, quiet, name) {
            (true, true, "PAGER") => Some("parent fixture pager"),
            (false, true, _) => Some(value),
            _ => None,
        };
        assert_eq!(env::var(name).ok().as_deref(), expected, "{name}");
    }
    if proxy {
        let arg = |key| args.iter().position(|arg| arg == key).unwrap() + 1;
        assert_eq!(args[arg("--client-usage")], "uncompressed");
        if let Ok(upstream) = env::var("TOKENFOLD_TEST_GEMINI") {
            assert_eq!(args[arg("--upstream")], upstream);
            assert_eq!(args[arg("--upstream-provider")], "gemini");
        }
        if let Ok(dir) = env::var("TOKENFOLD_TEST_DEBUG") {
            assert_eq!(args[arg("--debug-dump-dir")], dir);
        } else {
            assert!(!args.iter().any(|a| a == "--debug-dump-dir"));
        }
        let listener = TcpListener::bind(&args[arg("--bind")]).unwrap();
        let addr = listener.local_addr().unwrap();
        let state = env::var("TOKENFOLD_TEST_PROXY_EXITED").unwrap();
        let version = env::var("TOKENFOLD_TEST_PROXY_VERSION").unwrap();
        let fingerprint = env::var("TOKENFOLD_TEST_PROXY_FINGERPRINT").unwrap();
        let registered = !args.iter().any(|a| a == "--stateless");
        println!(
            r#"{{"bind":"{addr}","service":"tokenfold-proxy","version":"{version}","preset":"balanced","pid":{},"instance_id":"test-owned","upstream_sha256":"{fingerprint}","registered":{registered},"uncompressed_client_usage":true}}"#,
            std::process::id()
        );
        io::stdout().flush().unwrap();
        let _ = io::stdin().read(&mut [0]);
        std::fs::write(state, b"closed").unwrap();
    } else if let Ok(file) = env::var("TOKENFOLD_TEST_FILE") {
        assert!(env::var("NO_PROXY").unwrap().contains("127.0.0.1"));
        let content = if file == "1" {
            assert!(env::var_os("OPENCODE_CONFIG_CONTENT").is_none());
            let path = std::path::PathBuf::from(env::var_os("OPENCODE_CONFIG").unwrap());
            assert!(path.is_absolute());
            assert_eq!(
                path,
                env::current_dir().unwrap().join(".opencode/tokenfold.json")
            );
            std::fs::read_to_string(path).unwrap()
        } else {
            assert!(env::var_os("OPENCODE_CONFIG").is_none());
            env::var("OPENCODE_CONFIG_CONTENT").unwrap()
        };
        println!("{content}");
        std::process::exit(47);
    } else if let Ok(mode) = env::var("TOKENFOLD_TEST_PROJECT") {
        assert!(env::var_os("ANTHROPIC_BASE_URL").is_none());
        let settings = std::fs::read(".claude/settings.local.json").unwrap();
        if mode == "wait" {
            println!("ready");
            io::stdout().flush().unwrap();
            let _ = io::stdin().read(&mut [0]);
        } else {
            io::stdout().write_all(&settings).unwrap();
        }
        std::process::exit(47);
    } else {
        let base = if let Ok(name) = env::var("TOKENFOLD_TEST_ROUTED_AGENT") {
            let credential = match name.as_str() {
                "openhands" => "LLM_API_KEY",
                "kimi" => "KIMI_API_KEY",
                "vibe" => "MISTRAL_API_KEY",
                _ => "OPENAI_API_KEY",
            };
            assert_eq!(env::var(credential).as_deref(), Ok("synthetic-agent-key"));
            match name.as_str() {
                "aider" => {
                    assert_eq!(
                        args,
                        [
                            "--model",
                            "openai/gpt-4o-mini",
                            "--message",
                            "literal prompt"
                        ]
                    );
                    let url = env::var("OPENAI_API_BASE").unwrap();
                    assert_eq!(env::var("OPENAI_BASE_URL").unwrap(), url);
                    assert_eq!(env::var("AIDER_OPENAI_API_BASE").unwrap(), url);
                    url.strip_suffix("/v1").unwrap().to_owned()
                }
                "goose" => {
                    assert_eq!(
                        args,
                        ["run", "--provider", "openai", "-t", "literal prompt"]
                    );
                    assert_eq!(env::var("GOOSE_PROVIDER").as_deref(), Ok("openai"));
                    assert_eq!(
                        env::var("OPENAI_BASE_PATH").as_deref(),
                        Ok("v1/chat/completions")
                    );
                    let origin = env::var("OPENAI_HOST").unwrap();
                    assert_eq!(env::var("OPENAI_BASE_URL").unwrap(), format!("{origin}/v1"));
                    origin
                }
                "openhands" => {
                    assert_eq!(args, ["--override-with-envs", "-t", "literal prompt"]);
                    assert_eq!(env::var("LLM_MODEL").as_deref(), Ok("openai/gpt-4o-mini"));
                    env::var("LLM_BASE_URL")
                        .unwrap()
                        .strip_suffix("/v1")
                        .unwrap()
                        .to_owned()
                }
                "kimi" => {
                    assert_eq!(
                        args,
                        ["--config", r#"{"telemetry":false}"#, "-p", "literal prompt"]
                    );
                    assert_eq!(env::var("KIMI_MODEL_NAME").as_deref(), Ok("kimi-k2.5"));
                    assert_eq!(env::var("KIMI_CLI_NO_AUTO_UPDATE").as_deref(), Ok("1"));
                    env::var("KIMI_BASE_URL")
                        .unwrap()
                        .strip_suffix("/v1")
                        .unwrap()
                        .to_owned()
                }
                "vibe" | "omp" => {
                    assert!(env::var("NO_PROXY").unwrap().contains("127.0.0.1"));
                    let config = if name == "vibe" {
                        assert_eq!(args, ["-p", "literal prompt"]);
                        assert_eq!(env::var("VIBE_ACTIVE_MODEL").as_deref(), Ok("tokenfold"));
                        env::var("VIBE_PROVIDERS").unwrap()
                    } else {
                        assert_eq!(
                            args,
                            ["--model", "tokenfold/gpt-4o-mini", "-p", "literal prompt"]
                        );
                        let dir =
                            std::path::PathBuf::from(env::var_os("PI_CODING_AGENT_DIR").unwrap());
                        assert!(dir.is_absolute());
                        assert_eq!(
                            dir,
                            std::path::PathBuf::from(env::var_os("TOKENFOLD_DATA_DIR").unwrap())
                                .join("omp")
                        );
                        std::fs::read_to_string(dir.join("models.yml")).unwrap()
                    };
                    println!("{config}");
                    std::process::exit(47);
                }
                _ => panic!("unknown agent"),
            }
        } else if env::var_os("TOKENFOLD_TEST_GEMINI").is_some() {
            let (key, unused, credential) =
                if env::var("GOOGLE_GENAI_USE_VERTEXAI").as_deref() == Ok("true") {
                    (
                        "GOOGLE_VERTEX_BASE_URL",
                        "GOOGLE_GEMINI_BASE_URL",
                        "GOOGLE_API_KEY",
                    )
                } else {
                    (
                        "GOOGLE_GEMINI_BASE_URL",
                        "GOOGLE_VERTEX_BASE_URL",
                        "GEMINI_API_KEY",
                    )
                };
            assert!(env::var_os(unused).is_none());
            assert_eq!(env::var(credential).as_deref(), Ok("synthetic-gemini-key"));
            assert_eq!(args, ["-p", "literal prompt"]);
            env::var(key).unwrap()
        } else {
            assert_eq!(env::var("ENABLE_TOOL_SEARCH").as_deref(), Ok("auto:5"));
            assert_eq!(
                args,
                [
                    "--model",
                    "sonnet[1m]",
                    "--prompt",
                    "spaces & | ; keep literal"
                ]
            );
            env::var("ANTHROPIC_BASE_URL").unwrap()
        };
        let addr: SocketAddr = base.strip_prefix("http://").unwrap().parse().unwrap();
        assert!(!addr.port().eq(&0));
        TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
        assert!(env::var("NO_PROXY").unwrap().contains("127.0.0.1"));
        println!("agent reached {addr}");
        std::process::exit(47);
    }
}
