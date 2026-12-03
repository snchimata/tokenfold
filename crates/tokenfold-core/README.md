# tokenfold-core

**Token-aware LLM context compression for Rust, with typed safety reports.**

`tokenfold-core` is the provider-neutral engine behind the Tokenfold SDK, CLI,
MCP server and proxy. Compress supported JSON, tool output, logs and diffs with
explicit policies and accounting; inspect the result before sending it to a model.
Core is model-free and does not send provider requests.

## Install

```sh
cargo add tokenfold-core
```

## Quick start

```rust
use tokenfold_core::{CompressionInput, Preset, CompressionPolicy, compress};

fn main() -> Result<(), tokenfold_core::TokenFoldError> {
let input = CompressionInput::json(br#"{ "items": [1, 2, 3] }"#.to_vec());
let policy = CompressionPolicy::builder()
    .preset(Preset::Balanced)
    .build()?;
let output = compress(input, &policy)?;
println!("saved {} tokens", output.report.saved_tokens);
Ok(())
}
```

Run the complete example with `cargo run -p tokenfold-core --example quickstart`.

## Safety contract

- Secret redaction runs first and cannot be disabled through the normal transform list.
- System messages, the latest user message, and structural diff lines are protected where
  applicable; a transform that violates a protected segment is rolled back.
- Every transform is rejected if it increases estimated tokens or exceeds its preset ratio cap.
- Reports disclose estimator provenance and best-effort/unreachable budget outcomes.
- Lossy JSON pruning is opt-in, requires durable retrieval, and publishes a marker only after the
  removed value is stored. Do not send preview bytes to a model.

`CompressionReport` is the compatibility-sensitive receipt for these decisions. Its canonical
v2 fixture and JSON Schema are in the [repository](https://github.com/snchimata/tokenfold/tree/main/tests/fixtures).
Exact local token counts do not imply exact provider framing or billing. Compression
and downstream answer quality depend on the input and representation.

## Documentation

[Rust API](https://docs.rs/tokenfold-core) · [Python and Node SDKs](https://github.com/snchimata/tokenfold) · [Examples](https://github.com/snchimata/tokenfold/tree/main/examples) · [Apache-2.0 license](https://github.com/snchimata/tokenfold/blob/main/LICENSE)
