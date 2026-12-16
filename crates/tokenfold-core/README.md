# tokenfold-core

Provider-neutral compression engine used by every Tokenfold binding and transport.

`cargo add tokenfold-core`

The default engine runs locally without a model or proxy.

```rust
use tokenfold_core::{CompressionInput, Preset, CompressionPolicy, compress};

let input = CompressionInput::json(br#"{ "items": [1, 2, 3] }"#.to_vec());
let policy = CompressionPolicy::builder()
    .preset(Preset::Balanced)
    .build()?;
let output = compress(input, &policy)?;
# Ok::<(), tokenfold_core::TokenFoldError>(())
```

From the Tokenfold repository, run the complete example with `cargo run -p tokenfold-core --example quickstart`.

`InputFormat::Auto` selects the compression format in core, before token accounting.
An explicit format always takes precedence. Captured commands use command output
as the unstructured fallback; other inputs use plain text.

## Detector checks

Run `cargo test -p tokenfold-core --test detector --locked -j 1 -- --nocapture` for
the hand-labelled regression corpus. It counts at least 30 samples per top-level
class, reports mismatches, and exercises the no-lossy rule for the code and
git-status fixtures as both command output and explicitly formatted diffs.

Run `cargo bench -p tokenfold-core --bench detector_bench --locked -j 1` to check the
5 ms p95 detector limit on exact 1 MB inputs. It measures release-mode
classification only (no file I/O or compression), with 40 single-threaded samples
after warmup for each fixture.

## Safety contract

- Secret redaction runs first and cannot be disabled through the normal transform list.
- System messages, the latest user message, and structural diff lines are protected where
  applicable; a transform that violates a protected segment is rolled back.
- Every transform is rejected if it increases estimated tokens or exceeds its preset ratio cap.
- Reports disclose estimator provenance and best-effort/unreachable budget outcomes.
- Lossy JSON pruning is opt-in, requires durable retrieval, and publishes a marker only after the
  removed value is stored. Do not send preview bytes to a model.

`CompressionReport` is the compatibility-sensitive receipt for these decisions. Its canonical
v2 fixture and JSON Schema live under `tests/fixtures/compression_report_v2*`.
