use serde_json::Value;
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};
use tokenfold_core::retrieval_store::hex_sha256;

const REQUEST: &str = r#"{ "model":"gpt-4o", "messages":[{"role":"user","content":[
    {"type":"text","text":"inspect"},
    {"type":"image_url","image_url":{"url":"data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=","detail":"high"}}
]}] }
"#;
const BOTH: &[&str] = &["--experimental", "--store-originals"];

#[test]
fn image_policy_needs_explicit_consent_and_a_recoverable_original() {
    let root = std::env::temp_dir().join(format!("tf-image-policy-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let store = root.join("store");
    let command = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tokenfold"));
        cmd.current_dir(&root)
            .env_clear()
            .env("HOME", &root)
            .env("USERPROFILE", &root)
            .env("TOKENFOLD_CONFIG_DIR", root.join("config"))
            .env("TOKENFOLD_DATA_DIR", root.join("data"))
            .env("TOKENFOLD_RETRIEVAL_STORE_PATH", &store)
            .env("TOKENFOLD_RETRIEVAL_NAMESPACE", "pictures")
            .env("TOKENFOLD_RETRIEVAL_TTL_SECONDS", "172800");
        cmd
    };
    let prepare = |flags: &[&str], input: &str| {
        let mut child = command()
            .args(["prepare-images", "--provider", "openai"])
            .args(flags)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // The CLI may refuse a missing consent flag before opening stdin.
        if let Err(err) = child.stdin.take().unwrap().write_all(input.as_bytes()) {
            assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe);
        }
        child.wait_with_output().unwrap()
    };

    #[cfg(not(feature = "image-resize"))]
    for provider in ["anthropic", "gemini"] {
        let output = command()
            .args(["prepare-images", "--provider", provider])
            .args(BOTH)
            .output()
            .unwrap();
        assert!(!output.status.success() && output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("image-resize"));
        assert!(!store.exists());
    }

    let secret = "sk-TESTONLY0123456789abcdefghijkl";
    for (flags, input) in [
        (&["--experimental"][..], REQUEST.to_owned()),
        (&["--store-originals"][..], REQUEST.to_owned()),
        (BOTH, REQUEST.replace("inspect", secret)),
        (
            BOTH,
            REQUEST.replace("inspect", &secret.replace("sk-", r"\u0073k-")),
        ),
        (
            BOTH,
            REQUEST.replace(r#""model":"#, r#""model":"other","model":"#),
        ),
        (
            BOTH,
            REQUEST.replace(r#""model":"#, r#""seed":18446744073709551617,"model":"#),
        ),
        (
            &[
                "--experimental",
                "--store-originals",
                "--retrieval-ttl-secs",
                "1",
            ][..],
            REQUEST.to_owned(),
        ),
    ] {
        let output = prepare(flags, &input);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("TESTONLY"));
        assert!(!store.exists());
    }

    let low = REQUEST.replace("high", "low");
    let expected: Value = serde_json::from_str(&low).unwrap();
    let noop = prepare(BOTH, &low);
    assert!(noop.status.success(), "{noop:?}");
    let unchanged: Value = serde_json::from_slice(&noop.stdout).unwrap();
    assert_eq!(unchanged["request"], expected);
    assert_eq!(unchanged["receipt"]["changed_images"], 0);
    assert_eq!(unchanged["receipt"]["lossy"], false);
    assert!(!store.exists());

    let output = prepare(BOTH, REQUEST);
    assert!(output.status.success(), "{output:?}");
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["request"], expected);
    let receipt = &result["receipt"];
    let hash = hex_sha256(REQUEST.as_bytes());
    assert_eq!(receipt["provider"], "openai");
    assert_eq!(receipt["original_sha256"], hash);
    assert_eq!(
        receipt["prepared_sha256"],
        hex_sha256(&serde_json::to_vec(&expected).unwrap())
    );
    assert_eq!(receipt["changed_images"], 1);
    assert_eq!(receipt["lossy"], true);
    assert_eq!(receipt["namespace"], "pictures");
    assert_eq!(receipt["ttl_seconds"], 172800);
    let restored = command()
        .args(["retrieve", &hash, "--retrieval-namespace", "pictures"])
        .output()
        .unwrap();
    assert!(restored.status.success(), "{restored:?}");
    assert_eq!(restored.stdout, REQUEST.as_bytes());
    fs::remove_dir_all(root).unwrap();
}
