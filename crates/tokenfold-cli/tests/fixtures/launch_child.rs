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
        assert_eq!(
            args.iter().any(|arg| arg == "--launch-long-history"),
            env::var("TOKENFOLD_TEST_LAUNCH_AGENT").as_deref() == Ok("claude")
        );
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
        if let Ok(name) = env::var("TOKENFOLD_TEST_ROUTED_AGENT") {
            if matches!(name.as_str(), "grok" | "hermes" | "droid") {
                assert!(args.iter().any(|arg| arg == "--no-env-proxy"));
                for key in ["OPENAI_API_KEY", "XAI_API_KEY", "FACTORY_API_KEY"] {
                    assert!(env::var_os(key).is_none(), "provider key leaked to proxy");
                }
                assert_eq!(args.iter().any(|arg| arg == "--mcp-http"), name == "hermes");
                assert!(addr.ip().is_loopback() && addr.port() != 0);
                std::fs::write("test-origin", format!("http://{addr}")).unwrap();
            }
        }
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
                "grok" => "XAI_API_KEY",
                "openhands" => "LLM_API_KEY",
                "kimi" => "KIMI_API_KEY",
                "vibe" => "MISTRAL_API_KEY",
                _ => "OPENAI_API_KEY",
            };
            if args == ["--version"] {
                assert!(env::var_os(credential).is_none());
                assert!(env::var_os("FACTORY_API_KEY").is_none());
                println!(
                    "{}",
                    match name.as_str() {
                        "grok" => "grok 1.0.112 fixture",
                        "hermes" => "Hermes Agent v0.19.0 fixture",
                        "droid" => "1.33.0",
                        _ => panic!("unexpected version probe"),
                    }
                );
                return;
            }
            assert_eq!(env::var(credential).as_deref(), Ok("synthetic-agent-key"));
            match name.as_str() {
                "grok" | "hermes" | "droid" => {
                    let home_var = match name.as_str() {
                        "grok" => "GROK_HOME",
                        "hermes" => "HERMES_HOME",
                        _ => "HOME",
                    };
                    let home = std::path::PathBuf::from(env::var_os(home_var).unwrap());
                    assert!(home.is_absolute() && home.is_dir());
                    println!("{}", home.display());
                    let base = std::fs::read_to_string("test-origin").unwrap();
                    if name == "grok" {
                        assert_eq!(args, ["-p", "literal prompt"]);
                        for key in ["GROK_XAI_API_BASE_URL", "GROK_MODELS_BASE_URL"] {
                            assert_eq!(env::var(key).unwrap(), format!("{base}/v1"));
                        }
                        assert_eq!(
                            env::var("GROK_MODELS_LIST_URL").unwrap(),
                            format!("{base}/v1/models")
                        );
                        base
                    } else {
                        let file = if name == "hermes" {
                            assert_eq!(
                                args,
                                [
                                    "chat",
                                    "--provider",
                                    "custom",
                                    "--model",
                                    "gpt-4o-mini",
                                    "-q",
                                    "literal prompt"
                                ]
                            );
                            home.join("config.yaml")
                        } else {
                            assert_eq!(
                                env::var("FACTORY_API_KEY").as_deref(),
                                Ok("synthetic-factory-key")
                            );
                            let file = home.join("settings.json");
                            assert_eq!(
                                args,
                                [
                                    "exec",
                                    "--settings",
                                    file.to_str().unwrap(),
                                    "--model",
                                    "custom:tokenfold",
                                    "--no-telemetry",
                                    "--no-cloud-sync",
                                    "literal prompt"
                                ]
                            );
                            file
                        };
                        let data = std::fs::read_to_string(file).unwrap();
                        assert!(
                            !data.contains("synthetic-agent-key")
                                && !data.contains("synthetic-factory-key")
                        );
                        if name == "hermes" {
                            let token = env::var("TOKENFOLD_LAUNCH_MCP_TOKEN").unwrap();
                            assert!(!token.is_empty() && !data.contains(&token));
                        }
                        assert!(env::var("NO_PROXY").unwrap().contains("127.0.0.1"));
                        println!("{data}");
                        std::process::exit(47);
                    }
                }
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
