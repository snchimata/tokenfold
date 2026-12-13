use super::Case;
use tokenfold_core::{CompressionInput, CompressionPolicy, Fidelity, Representation, TransformId};

pub(super) fn cases() -> Vec<Case> {
    use TransformId::*;
    // Match the lossless CLI simulation and SDK restoration fixtures.
    let prefix =
        r"C:\fixture workspace\dispatch runbooks\incident backup\deployment references\2026-12-10\";
    let paths = (0..10)
        .map(|id| format!("{prefix}report {id}.md"))
        .collect::<Vec<_>>()
        .join("\r\n");
    let hits = (0..8)
        .map(|id| format!("{prefix}report.md:{id}:hit"))
        .collect::<Vec<_>>()
        .join("\r\n");
    let mut table = String::from("id,description\n");
    for id in 0..32 {
        table.push_str(&format!("{id},consolidated maintenance records await warehouse worker confirmation after inventory reconciliation\n"));
    }
    let line = "repeated dispatch diagnostic preserves trailing space \r\n";
    let stanza = "inventory stage finished; counters remain stable\r\nnext handoff waits for the dispatcher\r\n \r\n\r\n";
    let title = "\x1b]2;Inventory dispatch monitor and queue identifier\x07";
    let hyperlink = "\x1b]8;;https://example.invalid/runbooks/inventory-staging\x1b\\";
    let terminal = (0..12)
        .map(|id| format!("{title}\x1b[?25l\x1b[1;38:2:2:4:8m{hyperlink}worker 東京 {id}\x1b]8;;\x1b\\\x1b[0m\x1b[?25h\r\n"))
        .collect::<String>();
    let rows = (0..22)
        .map(|id| {
            serde_json::json!({
                "very_long_repeated_worker_route_identifier": id,
                "long_repeated_worker_status_description": "inventory ready",
                "long_repeated_timestamp_checkpoint_value": u64::MAX,
            })
        })
        .collect::<Vec<_>>();
    let pretty = serde_json::to_string_pretty(&rows)
        .unwrap()
        .replace('\n', "\r\n");
    let mixed =
        format!("結果: worker report follows\r\n~~~json\r\n{pretty}\r\n~~~\r\nend of report\r\n");
    [
        (SearchFold, hits),
        (PathFold, paths),
        (TableFold, table),
        (StanzaRuns, stanza.repeat(20)),
        (LineRuns, line.repeat(20)),
        (TerminalCleanup, terminal),
        (MixedSections, mixed),
    ]
    .into_iter()
    .map(|(transform, text)| {
        let id = transform.as_str();
        Case {
            id,
            input: text.into_bytes(),
            make: if transform == TerminalCleanup {
                CompressionInput::command_output
            } else {
                CompressionInput::plain_text
            },
            policy: CompressionPolicy::builder()
                .fidelity(Fidelity::Lossless)
                .representation(Representation::Json)
                .enable(id)
                .restrict_compressors(&[id.to_owned()])
                .unwrap()
                .build()
                .unwrap(),
        }
    })
    .collect()
}
