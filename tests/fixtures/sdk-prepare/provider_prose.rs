use serde_json::{Value, json};
use std::path::Path;
use tokenfold_core::retrieval_store::{
    MarkerKind, RetrievalOutcome, RetrievalStore, RetrievalStrategy, hex_sha256, resolve_markers,
};
use tokenfold_core::transforms::text_select;

pub const PATH: &str = "/messages/2/content";
const ANSWER: &str = "線路的重試延遲是七秒。";
const FRAME_SHA256: &str = "b43517441f01f0e1e2277b02ae370620aaaa61a5f572fcb607d14a3c9cc18744";

pub fn request() -> (Value, String) {
    let filler = "The port staff checks inventory before dispatch. ".repeat(72);
    let source = format!("# Dispatch\r\nIntro.\r\n{filler}{ANSWER}{filler}\r\nEnd.\r\n");
    let request = json!({"model":"gpt-4o","metadata":{"preserve":"雪  opaque"},"messages":[
        {"role":"user","content":[{"type":"text","text":"線路重試延遲是多少？"}]},
        {"role":"assistant","content":null,"tool_calls":[
            {"type":"function","id":"dispatch-1","function":{"name":"dispatch","arguments":"{}"}}
        ]},
        {"role":"tool","tool_call_id":"dispatch-1","content":source}
    ]});
    (request, source)
}

pub fn assert_published(wire: &[u8], store: &Path, source: &str) -> String {
    let body: Value = serde_json::from_slice(wire).unwrap();
    let frame = body.pointer(PATH).unwrap().as_str().unwrap();
    assert!(frame.len() < source.len());
    assert!(frame.contains(ANSWER));
    let store = RetrievalStore::filesystem(store);
    let allowed = ["default".into()];
    let RetrievalOutcome::Found(restored) =
        resolve_markers(frame.as_bytes(), Some(&store), "default", &allowed, None).unwrap()
    else {
        panic!("provider forwarded a frame without recoverable evidence")
    };
    assert_eq!(restored.kind, Some(MarkerKind::Text));
    assert_eq!(restored.bytes, source.as_bytes());
    let parsed: Value = serde_json::from_str(frame).unwrap();
    let mut originals = 0;
    for part in parsed["$tf_text_v1"].as_array().unwrap() {
        let Some(hash) = part["$tf_ref"]["hash"].as_str() else {
            continue;
        };
        let RetrievalOutcome::Found(entry) =
            store.retrieve_with_metadata_authorized(hash, "default", &allowed, None)
        else {
            panic!("unpublished original")
        };
        assert_eq!(
            entry.strategies,
            [RetrievalStrategy::new(
                text_select::TRANSFORM_ID,
                text_select::TRANSFORM_VERSION
            )]
        );
        originals += 1;
    }
    assert_eq!(originals, restored.marker_count);
    assert!(originals >= 2);
    assert_eq!(hex_sha256(frame.as_bytes()), FRAME_SHA256);
    frame.into()
}
