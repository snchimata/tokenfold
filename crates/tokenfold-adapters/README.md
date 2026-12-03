# tokenfold-adapters

**Provider-wire adapters and context-selection primitives for Tokenfold.**

`tokenfold-adapters` adds explicit OpenAI- and Anthropic-shaped request handling,
tool-result compression, deduplication and experimental selection to the Rust
compression engine. No provider SDK, bundled model or automatic network call is
required. Callers control which policies are enabled.

```sh
cargo add tokenfold-adapters tokenfold-core
```

## Capabilities

- `compress_for` and `verify_shape_parity`: OpenAI/Anthropic wire-shape checks.
- `observation`: opt-in OpenAI tool-result JSON compression with envelope validation,
  protected content, thresholds and no-growth fallback.
- `session`: in-process commitments or opt-in locked, bounded fingerprint snapshots
  for restart-safe observation idempotence; not durable history compaction.
- `dedup`: conservative duplicate encoding with public-decoder byte round-trip checks.
- `manifest::build_task_manifest`: caller-declared task/revision and required state;
  missing provenance, conflicting facts or exceeded limits reject the manifest.
- `tools::select_tools_for_query`: deterministic lexical ranking, preserved JSON values
  and key order, forced/companion tools and a caller-owned discovery tool.
- `select`: experimental text/ID mapping, approved direct-child scorer invocation with
  deadline/cancellation, strict score validation, whole-group selection and prompt recount.
  No model runtime is bundled and auxiliary model files remain caller-owned.
- `semantic`: experimental claim-backed literal extraction, **not** a verified generative
  summarizer. Its synchronous strategy interface cannot enforce a hard inference deadline.

Policies are disabled by default. Callers own task association, authorized catalogs,
discovery execution, prompt insertion and recovery. No host hooks are installed.
Framework names denote compatible wire shapes, not independently qualified SDK integrations.
JSON value preservation does not promise preservation of original JSON whitespace.

```rust
use tokenfold_adapters::{compress_for, AdapterFormat};
use tokenfold_core::CompressionPolicy;

fn main() -> Result<(), tokenfold_core::TokenFoldError> {
let policy = CompressionPolicy::builder().build()?;
let result = compress_for(AdapterFormat::OpenAiChat,
    br#"{"messages":[{"role":"user","content":"Hello"}]}"#, &policy)?;
println!("{} bytes", result.bytes.len());
Ok(())
}
```

Experimental helpers have not established live task-quality or cache non-inferiority.
Do not silently substitute them for default presets.

## Documentation

[Rust API](https://docs.rs/tokenfold-adapters) · [Tokenfold overview](https://github.com/snchimata/tokenfold) · [Select setup](https://github.com/snchimata/tokenfold/blob/main/docs/sdk-migration.md#explicit-select-provisioning-and-consent) · [License](https://github.com/snchimata/tokenfold/blob/main/LICENSE)
