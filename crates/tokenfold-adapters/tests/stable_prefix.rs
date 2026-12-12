use std::fs;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tokenfold_adapters::{
    AdapterFormat,
    observation::{ObservationPolicy, compress_observations_with_pin_since},
    session::SessionLedger,
};
use tokenfold_core::{CompressionPolicy, Fidelity, Representation};

fn append_turn(body: &mut Value, format: AdapterFormat, seed: u32, turn: u32) {
    let id = format!("call_{seed:08x}{turn:08x}");
    let rows: Vec<_> = (0..12 + seed)
        .map(|row| {
            json!({"id": row, "state": "ready", "worker": r#"shard \ east \ "café""#,
                   "detail": format!("completed durable queue batch {seed}-{turn}-{row}")})
        })
        .collect();
    let text = serde_json::to_string_pretty(&rows).unwrap();
    let pair = match format {
        AdapterFormat::OpenAiChat => [
            json!({"role":"assistant","tool_calls":[{"id":id,"type":"function",
                "function":{"name":"queue","arguments":"{}"}}]}),
            json!({"role":"tool","tool_call_id":id,"content":text}),
        ],
        AdapterFormat::AnthropicMessages => [
            json!({"role":"assistant","content":[{"type":"tool_use","id":id,"name":"queue","input":{}}]}),
            json!({"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":text}]}),
        ],
        _ => unreachable!(),
    };
    body["messages"].as_array_mut().unwrap().extend(pair);
}

#[test]
fn generated_lineages_preserve_their_wire_prefix_after_ledger_reopen() {
    let root = std::env::temp_dir().join(format!(
        "tokenfold-stable-prefix-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&root).unwrap();
    let path = root.join("lineages.json");
    let open = || SessionLedger::open_persistent(&path, Duration::from_secs(300), 8).unwrap();
    let observe = ObservationPolicy {
        enabled: true,
        min_content_tokens: 1,
    };
    let policies = [Representation::Json, Representation::Folded].map(|representation| {
        CompressionPolicy::builder()
            .fidelity(Fidelity::Lossless)
            .representation(representation)
            .build()
            .unwrap()
    });
    let run =
        |ledger: &SessionLedger, id: &str, format, input: &[u8], policy: &CompressionPolicy| {
            compress_observations_with_pin_since(
                format,
                input,
                &observe,
                policy,
                Some((ledger, Some(id))),
                Instant::now(),
            )
            .unwrap()
        };

    let ledger = open();
    let mut lineages = Vec::new();
    for seed in 0..4 {
        let (format, model) = if seed % 2 == 0 {
            (AdapterFormat::OpenAiChat, "gpt-4o")
        } else {
            (AdapterFormat::AnthropicMessages, "claude-sonnet-4-6")
        };
        let id = format!("lineage-{seed}");
        let policy = (seed / 2) as usize;
        let mut body =
            json!({"model":model,"messages":[{"role":"user","content":"Check / the queue."}]});
        append_turn(&mut body, format, seed, 1);
        let raw = serde_json::to_vec(&body).unwrap();
        let (first, pin) = run(&ledger, &id, format, &raw, &policies[policy]);
        assert!(
            first.bytes.len() < raw.len(),
            "{id}: first tool result was not reduced"
        );
        lineages.push((
            seed,
            format,
            id,
            policy,
            body,
            raw,
            first.bytes,
            pin.unwrap(),
        ));
    }
    assert_ne!(lineages[0].7, lineages[2].7);
    assert_ne!(lineages[1].7, lineages[3].7);
    drop(ledger);

    let ledger = open();
    for (seed, format, id, policy, mut body, raw, prefix, pin) in lineages.into_iter().rev() {
        let previous: Value = serde_json::from_slice(&prefix).unwrap();
        let result = match format {
            AdapterFormat::OpenAiChat => &previous["messages"][2]["content"],
            AdapterFormat::AnthropicMessages => &previous["messages"][2]["content"][0]["content"],
            _ => unreachable!(),
        }
        .as_str()
        .unwrap();
        let peer = format!("lineage-{}", (seed + 2) % 4);
        let now = Instant::now();
        assert!(
            ledger.is_committed(Some(&id), result, now),
            "{id}: lost its emitted result"
        );
        assert!(
            !ledger.is_committed(Some(&peer), result, now),
            "{peer}: inherited {id}'s result"
        );

        append_turn(&mut body, format, seed, 2);
        let next = serde_json::to_vec(&body).unwrap();
        let raw_tail = next.strip_prefix(raw.strip_suffix(b"]}").unwrap()).unwrap();
        let (replayed, next_pin) = run(&ledger, &id, format, &next, &policies[1 - policy]);
        assert_eq!(
            next_pin,
            Some(pin),
            "{id}: original pin did not survive reopening"
        );
        let tail = replayed
            .bytes
            .strip_prefix(prefix.strip_suffix(b"]}").unwrap())
            .unwrap_or_else(|| panic!("{id}: previous wire prefix changed"));
        assert!(
            tail.len() < raw_tail.len(),
            "{id}: appended result was not reduced"
        );
    }
    drop(ledger);
    fs::remove_file(path.with_extension("ledger-lock")).unwrap();
    fs::remove_file(path).unwrap();
    fs::remove_dir(root).unwrap();
}
