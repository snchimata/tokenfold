use super::Case;
use serde_json::json;
use tokenfold_core::{CompressionInput, CompressionPolicy, Representation, TransformId};

pub(super) fn cases() -> Vec<Case> {
    use TransformId::*;

    let rows = (0..24)
        .map(|id| {
            json!({
                "dispatch_worker_identifier": id,
                "remaining_delivery_attempts": id % 3,
                "warehouse_inventory_ready": id % 2 == 0,
            })
        })
        .collect::<Vec<_>>();
    let diagnostic = json!({
        "message": "The synthetic dispatch worker has not reached the readiness barrier yet.",
        "remaining_attempts": 3,
    });
    let diagnostics = (0..24)
        .map(|id| (format!("job-{id:03}"), diagnostic.clone()))
        .collect::<serde_json::Map<_, _>>();
    let status = "consolidated maintenance records await warehouse worker confirmation after inventory reconciliation";
    // Scalar examples can be shortened without dropping any JSON object keys.
    let schema = json!({
        "model": "gpt-4o",
        "messages": [{"role":"user", "content":"Look up a dispatch record."}],
        "tools": [{"type":"function", "function":{
            "name":"lookup_record",
            "parameters":{"type":"object","required":["id"],"properties":{
                "id":{"type":"string","description":"Opaque record identifier.",
                      "examples":["rec_001","rec_002","rec_003","rec_004","rec_005"]}
            }}
        }}]
    });
    [
        (JsonMinify, serde_json::to_vec_pretty(&rows).unwrap()),
        (JsonFieldFold, serde_json::to_vec(&rows).unwrap()),
        (ScalarArrayFold, serde_json::to_vec(&[status; 22]).unwrap()),
        (JsonValueDict, serde_json::to_vec(&diagnostics).unwrap()),
        (SchemaCompaction, serde_json::to_vec(&schema).unwrap()),
    ]
    .into_iter()
    .map(|(transform, input)| {
        let id = transform.as_str();
        let mut policy = CompressionPolicy::builder()
            .enable(id)
            .restrict_compressors(&[id.to_owned()])
            .unwrap();
        if matches!(transform, JsonFieldFold | ScalarArrayFold) {
            policy = policy.representation(Representation::Folded);
        }
        Case {
            id,
            input,
            make: if transform == SchemaCompaction {
                CompressionInput::openai_json
            } else {
                CompressionInput::json
            },
            policy: policy.build().unwrap(),
        }
    })
    .collect()
}
