use std::{env, fs, process::Command};

use serde_json::{Value, json};
use tokenfold_core::{sdk::SdkClient, stats::generate_request_id};

#[test]
fn sdk_ledger_preserves_the_rate_at_preparation() {
    const CHILD: &str = "TOKENFOLD_TEST_SDK_PRICE";
    let Ok(rate) = env::var(CHILD) else {
        let dir = env::temp_dir().join(format!("tokenfold-sdk-prices-{}", generate_request_id()));
        fs::create_dir(&dir).unwrap();
        // Each process gets a fresh configured model registry but the same ledger.
        for input in [500, 750] {
            fs::write(
                dir.join("models.toml"),
                format!("[pricing.\"gpt-4o\"]\ninput={input}\ncached=250\noutput=1000\n"),
            )
            .unwrap();
            let child = Command::new(env::current_exe().unwrap())
                .args(["--exact", "sdk_ledger_preserves_the_rate_at_preparation"])
                .env(CHILD, input.to_string())
                .env("TOKENFOLD_CONFIG_DIR", &dir)
                .env_remove("TOKENFOLD_SDK_OFF")
                .status()
                .unwrap();
            assert!(child.success());
        }
        let rows = fs::read_to_string(dir.join("ledger.db")).unwrap();
        assert_eq!(rows.lines().count(), 2);
        assert!(!rows.contains("gpt-4o"));
        fs::remove_dir_all(dir).unwrap();
        return;
    };

    let rate: u64 = rate.parse().unwrap();
    let dir = env::var("TOKENFOLD_CONFIG_DIR").unwrap();
    let client = SdkClient::open(&json!({"ledger":true, "data_dir":dir}).to_string()).unwrap();
    let stats = || serde_json::from_str::<Value>(&client.stats_json().unwrap()).unwrap();
    let nanos = |row: &Value| {
        assert_eq!(row["saved_cost_basis"], "estimated");
        (row["saved_cost"].as_f64().unwrap() * 1e9).round() as u64
    };
    let previous = stats();
    assert!(previous["saved_cost"].is_null());
    let historical = previous["ledger"]["saved"].as_u64().unwrap();
    if rate != 500 {
        assert!(historical > 0);
        assert_eq!(nanos(&previous["ledger"]), historical * 500);
    }
    let text =
        serde_json::to_string_pretty(&json!({"items": (0..100).collect::<Vec<_>>()})).unwrap();
    let call = json!({
        "input":{"kind":"text", "text":text},
        "options":{"model":"gpt-4o", "format":"json"}
    });
    let reply: Value =
        serde_json::from_str(&client.prepare_json(&call.to_string()).unwrap()).unwrap();
    let saved = reply["saved"].as_u64().unwrap();
    assert!(saved > 0);
    let snapshot = stats();
    assert_eq!(nanos(&snapshot), saved * rate);
    assert_eq!(nanos(&snapshot["ledger"]), historical * 500 + saved * rate);
}
