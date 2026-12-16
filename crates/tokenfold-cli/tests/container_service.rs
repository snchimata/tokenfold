#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::process::Command;

const TOKEN: &str = "fixture-secret-not-for-argv";
const IMAGE: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

// This is the entire PATH. Only shell builtins are available, not a container daemon.
const ENGINE: &str = r#"#!/bin/sh
set -eu
cd "${0%/*}"
echo "$*" >> calls
echo fixture-secret-not-for-argv >&2
case "${0##*/} $1 $2" in
    "docker --context default") shift 2 ;;
    "podman --remote=false container"|"podman --remote=false volume") shift ;;
    *) exit 20 ;;
esac
if [ "$1 $2" != "container create" ]; then
    [ -z "${TOKENFOLD_PROXY_TOKEN+x}" ]
fi
if [ "$1" = volume ]; then
    case "$2" in
        ls) if [ -f volume ]; then echo tokenfold-data; fi ;;
        create) [ ! -f volume ]; echo v1 > volume; echo tokenfold-data ;;
        inspect)
            read -r owner < volume
            echo '[{"Name":"tokenfold-data","Driver":"local","Labels":{"io.tokenfold.service":"'"$owner"'"},"Options":null}]' ;;
        *) exit 23 ;;
    esac
    exit 0
fi
[ "$1" = container ]
shift
id=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb
image=sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
if [ "${0##*/}" = podman ]; then image=${image#sha256:}; fi
state=absent
if [ -f state ]; then read -r state < state; fi
case "$1" in
    ls)
        if [ "$state" != absent ]; then echo tokenfold-proxy; fi ;;
    inspect)
        [ "$state" != absent ]
        host=127.0.0.1
        if [ -f public ]; then host=0.0.0.0; fi
        label=v1
        if [ -f foreign ]; then label=other; fi
        echo '[{"Id":"'"$id"'","Name":"/tokenfold-proxy","Image":"'"$image"'",
        "Config":{"Labels":{"io.tokenfold.service":"'"$label"'"},"Env":["TOKENFOLD_PROXY_TOKEN=fixture-secret-not-for-argv","TOKENFOLD_PROXY_UPSTREAM=https://api.example.invalid"]},
        "HostConfig":{"ReadonlyRootfs":true,"PortBindings":{"8787/tcp":[{"HostIp":"'"$host"'","HostPort":"8787"}]}},
        "Mounts":[{"Type":"volume","Name":"tokenfold-data","Destination":"/data"}],
        "State":{"Status":"'"$state"'"}}]' ;;
    create)
        [ "$state" = absent ]
        [ "$TOKENFOLD_PROXY_TOKEN" = fixture-secret-not-for-argv ]
        [ "$TOKENFOLD_PROXY_UPSTREAM" = https://api.example.invalid ]
        echo created > state
        echo "$id" ;;
    start|restart|stop|rm)
        [ "$#" = 2 ] && [ "$2" = "$id" ] || exit 21
        case "$1" in
            stop) echo exited > state ;;
            rm) [ "$state" = exited ]; echo absent > state ;;
            *) echo running > state ;;
        esac ;;
    *) exit 22 ;;
esac
"#;

#[test]
fn container_services_are_local_owned_and_do_not_disclose_tokens() {
    for runtime in ["docker", "podman"] {
        let root = std::env::temp_dir().join(format!(
            "tokenfold-{runtime}-{}",
            tokenfold_core::stats::generate_request_id()
        ));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let engine = root.join(runtime);
        fs::write(&engine, ENGINE).unwrap();
        fs::set_permissions(&engine, fs::Permissions::from_mode(0o700)).unwrap();
        let calls = root.join("calls");
        let invoke = |action: &str| {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_tokenfold"));
            cmd.current_dir(&root)
                .env_clear()
                .env("HOME", &root)
                .env("PATH", &root)
                .args(["service", action, "--runtime", runtime, "--json"]);
            if matches!(action, "install" | "ensure") {
                cmd.env("TOKENFOLD_IMAGE", IMAGE)
                    .env("TOKENFOLD_PROXY_TOKEN", TOKEN)
                    .env("TOKENFOLD_PROXY_UPSTREAM", "https://api.example.invalid");
            }
            cmd
        };
        let check = |cmd: &mut Command, expected: Option<&str>| {
            let result = cmd.output().unwrap();
            for stream in [&result.stdout, &result.stderr] {
                assert!(!String::from_utf8_lossy(stream).contains(TOKEN));
            }
            assert_eq!(
                result.status.success(),
                expected.is_some(),
                "{runtime} {result:?}"
            );
            if let Some(state) = expected {
                let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
                assert_eq!(report["runtime"], runtime);
                assert_eq!(report["state"], state);
            }
        };

        for key in [
            "DOCKER_HOST",
            "DOCKER_CONTEXT",
            "CONTAINER_HOST",
            "CONTAINER_CONNECTION",
        ] {
            check(invoke("status").env(key, "remote"), None);
        }
        assert!(!calls.exists());
        check(invoke("install").args(["--proxy", "/tmp/proxy"]), None);
        check(invoke("ensure").args(["--profile", "claude"]), None);
        check(invoke("install").args(["--config", "/tmp/config"]), None);
        check(invoke("install").env_remove("TOKENFOLD_PROXY_TOKEN"), None);
        check(invoke("install").env("TOKENFOLD_IMAGE", "latest"), None);
        check(
            invoke("install").env("TOKENFOLD_PROXY_UPSTREAM", "http://upstream.invalid"),
            None,
        );
        assert!(!calls.exists());
        check(invoke("ensure").arg("--installed-only"), None);
        let volume = root.join("volume");
        assert!(!volume.exists());
        fs::write(&volume, "other\n").unwrap();
        check(&mut invoke("install"), None);
        fs::remove_file(&volume).unwrap();
        check(&mut invoke("install"), Some("created"));
        check(&mut invoke("start"), Some("running"));
        check(invoke("ensure").arg("--installed-only"), Some("running"));
        check(&mut invoke("status"), Some("running"));
        fs::write(&volume, "other\n").unwrap();
        for action in ["install", "ensure", "start", "restart"] {
            check(&mut invoke(action), None);
        }
        // A mismatched volume must not prevent shutdown or trigger automatic repair.
        check(&mut invoke("stop"), Some("exited"));
        fs::remove_file(&volume).unwrap();
        check(invoke("ensure").arg("--installed-only"), None);
        assert!(!volume.exists());
        fs::write(&volume, "v1\n").unwrap();
        check(&mut invoke("ensure"), Some("running"));
        check(&mut invoke("restart"), Some("running"));
        check(
            invoke("ensure").env("TOKENFOLD_PROXY_TOKEN", "changed"),
            None,
        );
        fs::write(root.join("public"), "").unwrap();
        check(invoke("ensure").arg("--installed-only"), None);
        fs::remove_file(root.join("public")).unwrap();
        fs::write(root.join("foreign"), "").unwrap();
        for action in ["stop", "restart", "uninstall"] {
            check(&mut invoke(action), None);
        }
        fs::remove_file(root.join("foreign")).unwrap();
        check(&mut invoke("uninstall"), Some("not-installed"));

        let log = fs::read_to_string(calls).unwrap();
        assert!(!log.contains(TOKEN));
        assert!(log.contains(" volume create --label io.tokenfold.service=v1 tokenfold-data"));
        assert!(!log.contains(" volume rm "));
        assert_eq!(fs::read_to_string(volume).unwrap(), "v1\n");
        let create = log
            .lines()
            .find(|line| line.contains(" container create "))
            .unwrap();
        for arg in [
            "--pull=never",
            "--restart=on-failure",
            "--read-only",
            "--publish 127.0.0.1:8787:8787",
            "--env TOKENFOLD_PROXY_TOKEN",
            "--env TOKENFOLD_PROXY_UPSTREAM",
            "source=tokenfold-data",
            IMAGE,
        ] {
            assert!(create.contains(arg), "{create}");
        }
        let mutations: Vec<_> = log
            .lines()
            .filter_map(|line| line.split_once(" container ")?.1.split_whitespace().next())
            .filter(|action| !matches!(*action, "inspect" | "ls"))
            .collect();
        assert_eq!(
            mutations,
            ["create", "start", "stop", "start", "restart", "stop", "rm"]
        );
        fs::remove_dir_all(root).unwrap();
    }
}
