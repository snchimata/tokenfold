# What happens to agent output?

These are local document counts from Tokenfold 0.7.0, not provider billing
or a measurement of an entire agent session. The CLI reports exact
`o200k_base` counts on stderr and writes the payload to stdout.

| Input | Original → output | Saved | Recovery |
| --- | ---: | ---: | --- |
| 640 synthetic dispatch lines, default | 11,520 -> 5,790 | 49.7% | Decode to identical bytes |
| 322 tracked crate paths, experimental | 3,802 → 1,948 | 48.8% | Decode to identical bytes |
| Core test run, default | 15,099 → 15,099 | 0% | Unchanged bytes |
| Eight dispatch lines | 144 → 102 | 29.2% | Decode to identical bytes |
| 28 Rust paths, experimental | 338 → 111 | 67.2% | Decode to identical bytes |
| 30 API records | 3,812 → 2,366 | 37.9% | Parse ordinary JSON |

Run these Bash commands from the 0.7 checkout with the matching
[CLI on your PATH](../../README.md#get-the-cli-and-proxy), Git and Python 3.
Use LF line endings and default settings. No model or provider key is needed.

## Scale the dispatch log

![Terminal demo: compress the log, find request 0043 and verify exact recovery.](../assets/tokenfold-dispatch.gif)

This synthetic workload repeats the eight-event fixture 80 times with distinct
request IDs. It measures default template compression, not a production session.
The CLI reports 11,520 input tokens and 5,790 output tokens with `o200k_base`.

```bash
tmp=$(mktemp -d)
python3 - "$tmp/dispatch.log" <<'PY'
from pathlib import Path
import sys
rows = Path("tests/golden/log_field_fold/dispatch.in.txt").read_bytes()
Path(sys.argv[1]).write_bytes(b"".join(
    rows.replace(b"request=00", f"request={i:02d}".encode()) for i in range(80)
))
PY
tokenfold compress "$tmp/dispatch.log" > "$tmp/packed"
tokenfold decode "$tmp/packed" | cmp "$tmp/dispatch.log" - && echo Identical
```

The first failure is still visible in the packed output as `0 0043 429 38`:
template zero, request 0043, status 429 and 38 milliseconds.

## Fold a workspace listing

![Terminal demo: 322 crate paths shrink by 1,854 tokens and decode byte for byte.](../assets/tokenfold-07-demo.gif)

At revision `9d0bc0fa`, the default CLI leaves this listing unchanged.
Opting into experimental path folding groups adjacent siblings, for example
`crates/tokenfold-adapters/{Cargo.toml,README.md}`. The decoder restores
the full listing, including order and line endings.

```bash
(
  tmp=$(mktemp -d)
  git ls-files crates > "$tmp/paths.txt"
  cd "$tmp" || exit 1
  tokenfold compress --enable path_fold --experimental paths.txt > packed
  tokenfold decode packed | cmp paths.txt - && echo "Identical"
)
```

## When the output stays the same

A Windows core test run produced 726 lines (700 passed, 21 ignored).
Default compression preserved stdout byte for byte, without saving tokens.
The elapsed time, test set and counts can vary. To check a fresh run:

```bash
tmp=$(mktemp -d)
cargo test --offline --locked -p tokenfold-core --lib -- --test-threads=1 --color=never > "$tmp/tests"
tokenfold compress "$tmp/tests" > "$tmp/result"
cmp "$tmp/tests" "$tmp/result"
```

## Find the rate-limited requests

![Requests 0042 and 0043 before and after folding. Request 0043 still shows status 429 and duration 38 ms.](../assets/tokenfold-terminal.svg)

The [dispatch log](../../tests/golden/log_field_fold/dispatch.in.txt)
repeats the same field names. The default CLI stores the template once
under `__tf_logfold1__`. The row `0 0043 429 38` refers to template 0,
request 0043, status 429 and a duration of 38 ms. Decode before passing
the log to a tool that expects its original format.

```bash
tmp=$(mktemp -d)
log=tests/golden/log_field_fold/dispatch.in.txt
tokenfold compress "$log" > "$tmp/log.fold"
cat "$tmp/log.fold"
tokenfold decode "$tmp/log.fold" | cmp "$log" -
```

## Shorten a directory listing

Keep using the same shell. The two flags explicitly opt into experimental
brace folding. The listing starts with `Paths (brace expansion v1):`
and groups adjacent filenames under one directory prefix. Treat this as
data, not shell code. Counts change when tracked files change.

```bash
git ls-files ':(glob)crates/tokenfold-core/src/transforms/*.rs' > "$tmp/paths"
tokenfold compress --enable path_fold --experimental "$tmp/paths" > "$tmp/paths.fold"
cat "$tmp/paths.fold"
tokenfold decode "$tmp/paths.fold" | cmp "$tmp/paths" -
```

The `cmp` checks exit successfully without printing anything on a match.
Neither example needs a retrieval store.

## Keep JSON directly readable

The default removes whitespace outside strings in this
[API response](../../examples/api_response.json). Compare parsed values,
not bytes. Keep the source if indentation or exact bytes matter.

```bash
tokenfold compress examples/api_response.json > "$tmp/compact.json"
python3 - "$tmp/compact.json" <<'PY'
import json, sys
from pathlib import Path

original = json.loads(Path("examples/api_response.json").read_bytes())
compact = json.loads(Path(sys.argv[1]).read_bytes())
assert compact == original and len(compact["results"]) == 30
PY
```
