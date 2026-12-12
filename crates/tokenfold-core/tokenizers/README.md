# Vendored tokenizer

`smollm2-135m-instruct.json` is the unmodified Apache-2.0 tokenizer from
[HuggingFaceTB/SmolLM2-135M-Instruct](https://huggingface.co/HuggingFaceTB/SmolLM2-135M-Instruct/tree/e682e54cd28bfbd993ed4549dbab7aafbd3e44b7)
at revision `e682e54cd28bfbd993ed4549dbab7aafbd3e44b7`. Tokenizer SHA-256:
`9ca9acddb6525a194ec8ac7a87f24fbba7232a9a15ffa1af0c1224fcd888e47c`.
No model weights or chat templates are included.
See the included [Apache-2.0 license](LICENSE).

## Compact tiktoken ranks (opt-in)

`cl100k_base.rankpairs` and `o200k_base.rankpairs` are immutable source
assets derived offline from the rank tables in the Cargo-locked
`tiktoken-rs` 0.7.0 crate. The reference BPE implementation, regexes and
special tokens are unchanged. The compact representation uses exact literals
or concatenations of two earlier ranks, with canonical ULEB128 tags. The
decoder checks lengths, references and the output bound; tests compare every
rank, all special IDs and encoding cases against the pinned upstream crate.

The assets and two specifications derive from tiktoken-rs at
[7c20dc69d6d71efceecd20daa7067fa92edea3ba](https://github.com/zurawiki/tiktoken-rs/tree/7c20dc69d6d71efceecd20daa7067fa92edea3ba);
see the included [upstream license](TIKTOKEN-RS-LICENSE). To regenerate, pass
the pinned crate's two local rank files to the stdlib-only
[packing script](../../../scripts/pack-tokenizer-ranks.py). It verifies the
source and output fingerprints; Cargo does not run the script or download
rank data during compilation. When changing the upstream pin, review both
factory specifications and rerun all parity, latency, and size checks.

Normal builds use the stock factories. The feature does not change registry
installation or the default release build. To verify the generated assets
without writing files:

```sh
python scripts/pack-tokenizer-ranks.py --check /path/to/assets/cl100k_base.tiktoken /path/to/assets/o200k_base.tiktoken
```

```sh
cargo test --locked --offline -p tokenfold-core --features compact-tokenizers --lib compact_bpe
```

## Default-build estimate

The default estimator counts with the bundled `o200k_base` encoding and
adjusts ASCII digit runs: SmolLM2 treats those digits individually. It does not
adjust other text and always reports `is_exact=false`. The
[24 held-out cases](../tests/fixtures/smollm2-calibration.json) compare counts
with Python Tokenizers 0.23.2, using no added tokens. Lower is better:

| Held-out group | Unadjusted absolute error | Adjusted absolute error |
| --- | ---: | ---: |
| JSON | 101 | 17 |
| Logs and code | 86 | 9 |
| Prose and scripts | 91 | 75 |
| Punctuation and edge cases | 28 | 18 |
| Total | 306 | 119 |

These are sums of absolute token-count errors, not percentage errors or
provider counts. To regenerate the reference counts from the repo root with
`tokenizers==0.23.2` installed:

```python
import json
from pathlib import Path
from tokenizers import Tokenizer

core = Path("crates/tokenfold-core")
model = Tokenizer.from_file(str(core / "tokenizers/smollm2-135m-instruct.json"))
fixtures = core / "tests/fixtures/smollm2-calibration.json"
for group, text, _ in json.loads(fixtures.read_text(encoding="utf-8")):
    print(json.dumps([group, text, len(model.encode(text, add_special_tokens=False).ids)]))
```
