# Alpha 1 wrap marker handoff

These are unmodified outputs of a local Windows build of
`886be33fa199041ad127eb68f3c0444ae95ff7eb` reporting `tokenfold 0.7.0-alpha.1`.
The historical Git archive was built in isolation with only its workspace and
local dependency versions changed from `0.6.2` to `0.7.0-alpha.1`; external
lock entries were unchanged. The command was `cargo build --offline --locked
-j 1 -p tokenfold-cli`, with debug info and incremental compilation disabled.

| File | Producer output | SHA-256 |
| --- | --- | --- |
| `capture.bin` | Exact stdout from historical `wrap` (551 bytes) | `97693ac51d2e117a3585ce2aa07d129ec2420da15e09ebd09486cdbf55e9b10b` |
| `original.bin` | Version-1 store's payload (2,762 bytes), byte-identical to the synthetic input | `d494d1b3508748a064940b20753a2e7c6c25eebb8e96ddb8c2d0850373fdd2ec` |
| `entry.json` | Version-1 store's metadata sidecar | `48dfae13473f0b73336860fd201815d58e0c41510b56026737701cc87cb9e444` |

To reproduce in a temporary Git directory, write UTF-8/LF input with lines
`test legacy_case_{n:03} ... ok` for `n = 0..95`, followed by
`test legacy_final_雪 ... FAILED` and `test result: FAILED. 96 passed; 1 failed`.
End every line with LF. Make it a Git blob with
`git hash-object -w --no-filters -- original.bin`. Configure a trusted
project filter with `match_command = ["git", "cat-file", "blob"]` and a
`max_lines` stage at `limit = 12`. Set an absolute scratch retrieval store,
namespace `team alpha bytes=draft`, and `ttl_seconds = 86400`. Run the
historical binary, with analytics disabled, as:

```text
tokenfold --quiet wrap --store-originals --config tokenfold.toml -- git cat-file blob <git-blob-id>
```

The portable test copies the snapshot into the legacy filesystem layout
and rebases only the storage clock, without re-storing the bytes through the
current writer. It verifies the complete capture and standalone marker,
including the full namespace, and then checks expiry, size and integrity.
