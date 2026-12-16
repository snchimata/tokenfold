use super::*;
use std::io::Write;
use std::process::Command;

pub(super) const VERSION: &str = "1.33.0";
const ID: &str = "custom:tokenfold";
const FLAGS: [&str; 4] = ["--model", ID, "--no-telemetry", "--no-cloud-sync"];

fn provider_key(origin: &str) -> Result<&'static str, TokenFoldError> {
    runtime::validate_https_origin(origin)?;
    // Never automatically send the default provider's credential to another origin.
    Ok(if origin == "https://api.openai.com" {
        "OPENAI_API_KEY"
    } else {
        "TOKENFOLD_DROID_API_KEY"
    })
}

fn settings(address: std::net::SocketAddr, model: &str, key: &str) -> serde_json::Value {
    serde_json::json!({"customModels": [{
        "id": ID,
        "model": model,
        "displayName": "Tokenfold",
        "provider": "generic-chat-completion-api",
        "baseUrl": format!("http://{address}/v1"),
        "apiKey": format!("${{{key}}}"),
    }]})
}

pub(super) fn run(
    args: &LaunchArgs,
    config: Option<&Path>,
    upstream: &str,
    port: u16,
    mode: runtime::ProxyMode<'_>,
    mut env: BTreeMap<&'static str, String>,
) -> Result<i32, TokenFoldError> {
    let key = provider_key(upstream)?;
    let model = args.model.as_deref().unwrap_or("gpt-4o-mini");
    if !plain_model(model) || model.eq_ignore_ascii_case("auto") {
        return Err(invalid("Droid requires a plain provider model identifier"));
    }
    if args.mcp || args.one_million || args.tool_search.is_some() || args.wire_debug.is_some() {
        return Err(invalid(
            "Droid does not support launcher MCP, Claude options or wire debug",
        ));
    }
    if !(args.dry_run && args.forwarded.is_empty()
        || matches!(args.forwarded.as_slice(), [prompt] if !prompt.is_empty() && !prompt.to_string_lossy().starts_with('-')))
    {
        return Err(invalid(
            "Droid requires -- PROMPT without other native options",
        ));
    }

    env.insert("FACTORY_DROID_AUTO_UPDATE_ENABLED", "false".into());
    if args.dry_run {
        env.insert("HOME", "$TEMP".into());
        #[cfg(windows)]
        env.insert("USERPROFILE", "$TEMP".into());
        let mut argv = vec![
            "exec".into(),
            "--settings".into(),
            "$TEMP/settings.json".into(),
        ];
        argv.extend(FLAGS.map(str::to_owned));
        println!(
            "{}",
            crate::json_pretty(&Preview {
                target: Target {
                    agent: Agent::Droid,
                    routing: Routing::File,
                    upstream,
                    recorded_version: VERSION
                },
                env,
                argv,
                files: &["$TEMP/settings.json"],
                forwarded_arg_count: args.forwarded.len(),
                stateless: true,
                client_usage: UNCOMPRESSED_CLIENT_USAGE,
                wire_debug: None,
                service_profile: None,
            })?
        );
        return Ok(0);
    }
    for required in ["FACTORY_API_KEY", key] {
        if env::var_os(required).is_none_or(|v| v.is_empty()) {
            return Err(invalid(&format!("Droid requires {required}")));
        }
    }
    let home = crate::rtk::CaptureDir::private()?;
    let mut child = runtime::local_command("droid")?;
    let mut probe = Command::new(child.get_program());
    for command in [&mut child, &mut probe] {
        command.envs(&env).env("HOME", &home.0);
        #[cfg(windows)]
        command.env("USERPROFILE", &home.0);
        for (name, _) in env::vars_os() {
            let upper = name.to_string_lossy().to_ascii_uppercase();
            if upper.starts_with("FACTORY_")
                && upper != "FACTORY_API_KEY"
                && upper != "FACTORY_DROID_AUTO_UPDATE_ENABLED"
            {
                command.env_remove(name);
            }
        }
        command.env_remove(if key == "OPENAI_API_KEY" {
            "TOKENFOLD_DROID_API_KEY"
        } else {
            "OPENAI_API_KEY"
        });
    }
    probe
        .env_remove(key)
        .env_remove("FACTORY_API_KEY")
        .arg("--version");
    if !runtime::probe_output(probe, false).is_some_and(|out| out.trim() == VERSION) {
        return Err(invalid(&format!("Droid requires Factory CLI {VERSION}")));
    }
    runtime::run(
        Agent::Droid,
        config,
        upstream,
        port,
        mode,
        None,
        |address| {
            let path = home.0.join("settings.json");
            std::fs::File::create_new(&path)?
                .write_all(crate::json_pretty(&settings(address, model, key))?.as_bytes())?;
            child
                .args(["exec", "--settings"])
                .arg(path)
                .args(FLAGS)
                .args(&args.forwarded);
            Ok((child, None))
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn droid_only_uses_the_default_key_for_the_default_https_origin() {
        assert_eq!(
            provider_key("https://api.openai.com").unwrap(),
            "OPENAI_API_KEY"
        );
        for bad in [
            "http://127.0.0.1",
            "https://user@api.example",
            "https://api.example?x",
            "https://api.example#x",
            "https://api.example/v1",
            "https://bad_label.example",
            "https://a..b",
            "https://-bad.example",
        ] {
            assert!(provider_key(bad).is_err(), "{bad}");
        }
        let key = provider_key("https://api.example:8443").unwrap();
        let doc = settings("127.0.0.1:8888".parse().unwrap(), "fixture", key);
        let item = &doc["customModels"][0];
        assert_eq!(item["id"], ID);
        assert_eq!(item["baseUrl"], "http://127.0.0.1:8888/v1");
        assert_eq!(item["apiKey"], "${TOKENFOLD_DROID_API_KEY}");
        assert_eq!(item["model"], "fixture");
    }
}
