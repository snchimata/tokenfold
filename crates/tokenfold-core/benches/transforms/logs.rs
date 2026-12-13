use super::Case;
use tokenfold_core::{CompressionInput, CompressionPolicy, Fidelity, TaskScope, TransformId};

pub(super) fn cases() -> Vec<Case> {
    let dispatch = (41..=48)
        .map(|id| format!("worker dispatch complete request={id:04} status=200 duration_ms={id} source=internal\n"))
        .collect::<String>();
    let log = format!(
        "Starting server on port 8080\n{}Database connection established\nServer ready\n",
        "Connecting to database...\n".repeat(5)
    );
    let diff = b"diff --git a/f.rs b/f.rs
index 1234567..89abcde 100644
--- a/f.rs
+++ b/f.rs
@@ -1,7 +1,7 @@
 fn main() {
     let x = 1;
     let y = 2;
-    println!(\"{}\", x);
+    println!(\"{} {}\", x, y);
     let z = 3;
     let w = 4;
     println!(\"done\");
";
    let policy = |transform: TransformId| {
        let id = transform.as_str();
        let builder = CompressionPolicy::builder()
            .enable(id)
            .restrict_compressors(&[id.to_owned()])
            .unwrap();
        if transform == TransformId::LogFieldFold {
            builder.fidelity(Fidelity::Lossless)
        } else {
            let diff = transform == TransformId::DiffCompaction;
            builder
                .fidelity(Fidelity::Lossy)
                .allow_unrecoverable(true)
                .experimental(diff)
                .task_scope(if diff {
                    TaskScope::CodeReview
                } else {
                    TaskScope::General
                })
        }
        .build()
        .unwrap()
    };
    vec![
        Case {
            id: TransformId::LogFieldFold.as_str(),
            input: dispatch.into_bytes(),
            make: CompressionInput::command_output,
            policy: policy(TransformId::LogFieldFold),
        },
        Case {
            id: TransformId::LogCompaction.as_str(),
            input: log.into_bytes(),
            make: CompressionInput::command_output,
            policy: policy(TransformId::LogCompaction),
        },
        Case {
            id: TransformId::DiffCompaction.as_str(),
            input: diff.to_vec(),
            make: CompressionInput::git_diff,
            policy: policy(TransformId::DiffCompaction),
        },
        Case {
            id: "secret_redaction",
            input:
                b"Authorization: Bearer synthetic-placeholder-for-local-redaction-benchmark-only\n"
                    .to_vec(),
            make: CompressionInput::plain_text,
            policy: CompressionPolicy::builder()
                .fidelity(Fidelity::Lossless)
                .restrict_compressors(&[])
                .unwrap()
                .build()
                .unwrap(),
        },
    ]
}
