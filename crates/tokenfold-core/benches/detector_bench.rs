//! Run with `cargo bench -p tokenfold-core --bench detector_bench --locked -j 1`.

use std::{hint::black_box, time::Instant};

use tokenfold_core::router::{ContentKind, detect};

const BYTES: usize = 1_000_000;
const RUNS: usize = 40;
const P95_INDEX: usize = (RUNS * 95).div_ceil(100) - 1;

fn padded(payload: &str, byte: u8) -> Vec<u8> {
    assert!(payload.len() <= BYTES);
    let mut bytes = payload.as_bytes().to_vec();
    bytes.resize(BYTES, byte);
    bytes
}

fn dense_json() -> Vec<u8> {
    let row = r#"{"id":42,"name":"record","ok":true,"values":[1,2,3]},"#;
    let mut json = String::with_capacity(BYTES);
    json.push('[');
    for _ in 0..(BYTES - 1) / row.len() {
        json.push_str(row);
    }
    json.pop();
    json.push(']');
    padded(&json, b' ')
}

fn main() {
    let chat =
        r#"{"model":"example","messages":[{"role":"user","content":"Read this line\n\u2764"}]}"#;
    let phrase = r#"部署記録\t\u2764\npath=\"C:\\logs\"; "#;
    let chat = chat.replace(
        "Read this line",
        &phrase.repeat((BYTES - chat.len()) / phrase.len()),
    );
    let line = "The deployment record includes an independent verification step.\n";
    let prose = padded(&line.repeat(BYTES / line.len()), b' ');
    let patch = b"\n--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1 +1 @@\n-old\n+new\n";
    let mut late_diff = prose.clone();
    late_diff[BYTES - patch.len()..].copy_from_slice(patch);
    let mut late_binary = prose.clone();
    late_binary[BYTES - 1] = 0xff;
    let many_numbers = format!("[{}1]", "1,".repeat((BYTES - 3) / 2));
    let decimals = format!("[{}0.1]", "0.1,".repeat((BYTES - 5) / 4));
    let cases = [
        ("dense-json", dense_json(), ContentKind::Json),
        (
            "json-numbers",
            padded(&many_numbers, b' '),
            ContentKind::Json,
        ),
        ("json-decimals", padded(&decimals, b' '), ContentKind::Json),
        ("chat-json", padded(&chat, b' '), ContentKind::JsonMessages),
        ("prose", prose, ContentKind::Prose),
        ("late-diff", late_diff, ContentKind::Diff),
        ("late-binary", late_binary, ContentKind::Binary),
    ];
    let mut passed = true;
    for (name, bytes, kind) in cases {
        assert_eq!(bytes.len(), BYTES);
        for _ in 0..3 {
            assert_eq!(detect(black_box(&bytes)), kind, "{name}");
        }
        let mut durations = [0.0; RUNS];
        for elapsed_ms in &mut durations {
            let start = Instant::now();
            black_box(detect(black_box(&bytes)));
            *elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        }
        durations.sort_by(f64::total_cmp);
        let p95 = durations[P95_INDEX];
        println!("{name:12} p95 = {p95:.3} ms ({RUNS} runs; limit 5 ms)");
        passed &= p95 <= 5.0;
    }
    assert!(passed, "detector latency exceeded 5 ms p95 on 1 MB");
}
